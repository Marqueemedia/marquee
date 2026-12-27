//! SQL filter resolution and `SelectStatement` builder for library browse.
//!
//! Owns `BrowseFilterScope`, `BrowseSqlFilters`, `resolve_browse_filters`, and
//! `BrowseSqlFilters::base_select`. Does *not* own text/LIKE helpers (`browse::text_match`) or
//! execute queries (`browse::mod`, `browse::facets`).
//! Invariant: virtual library constraints always apply even during disjunctive facet queries.

use marquee_db::entities::{
    media_item_credits, media_item_genres, media_items, version_target_episodes,
    version_target_tags, version_targets,
};
use marquee_domain::{MediaType, VirtualMediaType};
use sea_orm::sea_query::{Alias, Expr, Func, Query, SelectStatement};

use super::text_match::{
    sql_flexible_text_match, sql_is_missing_expr, sql_sort_title_initial_expr,
};
use crate::read_models::types::{LibraryBrowseQuery, VirtualLibraryView};

const ASCII_LETTERS: [&str; 26] = [
    "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R", "S",
    "T", "U", "V", "W", "X", "Y", "Z",
];

#[derive(Debug, Clone, Copy)]
pub(super) struct BrowseFilterScope {
    pub(super) include_media_type: bool,
    pub(super) include_status: bool,
    pub(super) include_res: bool,
    pub(super) include_hdr: bool,
    pub(super) include_content_rating: bool,
    pub(super) include_label: bool,
    pub(super) include_monitored: bool,
    pub(super) include_starts_with: bool,
}

impl BrowseFilterScope {
    pub(super) const ALL: Self = Self {
        include_media_type: true,
        include_status: true,
        include_res: true,
        include_hdr: true,
        include_content_rating: true,
        include_label: true,
        include_monitored: true,
        include_starts_with: true,
    };

    pub(super) const WITHOUT_STARTS_WITH: Self = Self {
        include_media_type: true,
        include_status: true,
        include_res: true,
        include_hdr: true,
        include_content_rating: true,
        include_label: true,
        include_monitored: true,
        include_starts_with: false,
    };
}

pub(super) struct BrowseSqlFilters {
    pub(super) library_ids: Option<Vec<i64>>,
    pub(super) quality_profile_ids: Option<Vec<i64>>,
    pub(super) vl_monitored: Option<bool>,
    pub(super) monitored: Option<bool>,
    pub(super) cutoff_met: Option<bool>,
    pub(super) has_file: Option<bool>,
    pub(super) has_versions: Option<bool>,
    pub(super) wanted_missing: bool,
    pub(super) wanted_cutoff: bool,
    pub(super) vl_tag_ids: Vec<i64>,
    pub(super) query_tag_id: Option<i64>,
    pub(super) vl_genre_ids: Vec<i64>,
    pub(super) query_genre_id: Option<i64>,
    pub(super) query_person_id: Option<i64>,
    pub(super) vl_media_type: Option<&'static str>,
    pub(super) effective_media_type: Option<&'static str>,
    pub(super) vl_search: Option<String>,
    pub(super) query_search: Option<String>,
    pub(super) vl_status: Option<String>,
    pub(super) status_filter: Option<String>,
    pub(super) vl_resolutions: Vec<String>,
    pub(super) res_filter: Option<String>,
    pub(super) vl_hdrs: Vec<String>,
    pub(super) hdr_filter: Option<String>,
    pub(super) vl_content_ratings: Vec<String>,
    pub(super) content_rating_filter: Option<String>,
    pub(super) label_filter: Option<String>,
    pub(super) year_min: Option<i32>,
    pub(super) year_max: Option<i32>,
    pub(super) starts_with: Option<String>,
}

fn clean_lower(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
}

fn intersect_opt<T: PartialEq>(a: Option<T>, b: Option<T>) -> Result<Option<T>, ()> {
    match (a, b) {
        (Some(x), Some(y)) if x != y => Err(()),
        (Some(x), _) | (None, Some(x)) => Ok(Some(x)),
        (None, None) => Ok(None),
    }
}

/// Computes the strict AND intersection of `LibraryBrowseQuery` and optional `VirtualLibraryView`.
/// Returns `None` if the combined constraints are unsatisfiable (empty result set).
pub(super) fn resolve_browse_filters(
    query: &LibraryBrowseQuery,
    vl: Option<&VirtualLibraryView>,
) -> Option<BrowseSqlFilters> {
    let library_ids: Option<Vec<i64>> = if let Some(lib_id) = query.library_id {
        if let Some(v) = vl
            && !v.rules.library_ids.is_empty()
            && !v.rules.library_ids.contains(&lib_id)
        {
            return None;
        }
        Some(vec![lib_id.as_i64()])
    } else if let Some(v) = vl
        && !v.rules.library_ids.is_empty()
    {
        Some(v.rules.library_ids.iter().map(|i| i.as_i64()).collect())
    } else {
        None
    };

    let vl_monitored = vl.and_then(|v| v.rules.monitored);
    let effective_monitored = intersect_opt(query.monitored, vl_monitored).ok()?;
    let effective_cutoff =
        intersect_opt(query.cutoff_met, vl.and_then(|v| v.rules.cutoff_met)).ok()?;
    let effective_has_file =
        intersect_opt(query.has_file, vl.and_then(|v| v.rules.has_file)).ok()?;

    let quality_profile_ids: Option<Vec<i64>> = if let Some(qp_id) = query.quality_profile_id {
        if let Some(v) = vl
            && !v.rules.quality_profile_ids.is_empty()
            && !v.rules.quality_profile_ids.contains(&qp_id)
        {
            return None;
        }
        Some(vec![qp_id.as_i64()])
    } else if let Some(v) = vl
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
        return None;
    }

    let wanted_cutoff = query.wanted_cutoff == Some(true);
    if wanted_cutoff
        && (effective_monitored == Some(false)
            || effective_has_file == Some(false)
            || effective_cutoff == Some(true))
    {
        return None;
    }

    let vl_media_type = vl.and_then(|v| match v.media_type {
        VirtualMediaType::Any => None,
        VirtualMediaType::Movie => Some(MediaType::Movie),
        VirtualMediaType::Series => Some(MediaType::Series),
        VirtualMediaType::Anime => Some(MediaType::Anime),
    });
    let effective_media_type = intersect_opt(query.media_type, vl_media_type).ok()?;

    let query_search = clean_lower(query.search.as_deref());
    let vl_search = clean_lower(vl.and_then(|v| v.rules.search.as_deref()));

    let query_status = clean_lower(query.status.as_deref());
    let vl_status = clean_lower(vl.and_then(|v| v.rules.status.as_deref()));
    let status_filter = intersect_opt(query_status, vl_status.clone()).ok()?;

    let res_filter = clean_lower(query.resolution.as_deref());
    let hdr_filter = clean_lower(query.hdr.as_deref());
    let content_rating_filter = clean_lower(query.content_rating.as_deref());
    let label_filter = clean_lower(query.label.as_deref());

    let vl_resolutions: Vec<String> = vl
        .map(|v| {
            v.rules
                .resolutions
                .iter()
                .map(|s| s.to_lowercase())
                .collect()
        })
        .unwrap_or_default();
    let vl_hdrs: Vec<String> = vl
        .map(|v| {
            v.rules
                .hdr_formats
                .iter()
                .map(|s| s.to_lowercase())
                .collect()
        })
        .unwrap_or_default();
    let vl_content_ratings: Vec<String> = vl
        .map(|v| {
            v.rules
                .content_ratings
                .iter()
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let year_min = match (query.year_min, vl.and_then(|v| v.rules.year_min)) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    };
    let year_max = match (query.year_max, vl.and_then(|v| v.rules.year_max)) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    };
    if let (Some(ymin), Some(ymax)) = (year_min, year_max)
        && ymin > ymax
    {
        return None;
    }

    let starts_with = query
        .starts_with
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_uppercase());

    Some(BrowseSqlFilters {
        library_ids,
        quality_profile_ids,
        vl_monitored,
        monitored: effective_monitored,
        cutoff_met: effective_cutoff,
        has_file: effective_has_file,
        has_versions: query.has_versions,
        wanted_missing,
        wanted_cutoff,
        vl_tag_ids: vl
            .map(|v| v.rules.tag_ids.iter().map(|t| t.as_i64()).collect())
            .unwrap_or_default(),
        query_tag_id: query.tag_id.map(|t| t.as_i64()),
        vl_genre_ids: vl
            .map(|v| v.rules.genre_ids.iter().map(|g| g.as_i64()).collect())
            .unwrap_or_default(),
        query_genre_id: query.genre_id.map(|g| g.as_i64()),
        query_person_id: query.person_id.map(|p| p.as_i64()),
        vl_media_type: vl_media_type.map(|m| m.as_str()),
        effective_media_type: effective_media_type.map(|m| m.as_str()),
        vl_search,
        query_search,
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
    })
}

impl BrowseSqlFilters {
    pub(super) fn base_select(&self, scope: BrowseFilterScope) -> SelectStatement {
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
        if let Some(vm) = self.vl_monitored {
            stmt.and_where(
                Expr::col((version_targets::Entity, version_targets::Column::Monitored)).eq(vm),
            );
        }
        if scope.include_monitored
            && let Some(m) = self.monitored
        {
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
            // Aligned with dashboard.rs and wanted.rs: include Series/Anime targets with any
            // on-disk monitored episode below cutoff even if other episodes are still missing.
            let mut ep_sub = Query::select();
            ep_sub
                .expr(Expr::val(1))
                .from(version_target_episodes::Entity)
                .and_where(
                    Expr::col((
                        version_target_episodes::Entity,
                        version_target_episodes::Column::VersionTargetId,
                    ))
                    .equals((version_targets::Entity, version_targets::Column::Id)),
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
                        Expr::col((media_items::Entity, media_items::Column::MediaType))
                            .eq("movie")
                            .or(Expr::exists(ep_sub)),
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
                stmt.and_where(Expr::val(1).eq(0));
            }
        }

        stmt
    }
}
