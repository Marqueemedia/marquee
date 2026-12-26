//! Strictly read-only (`ReadDb`) wanted-missing and wanted-cutoff-unmet pagination projections.
//!
//! Owns `ReadModelService::wanted_missing` and `ReadModelService::wanted_cutoff` across
//! `version_targets`, `version_target_episodes`, `episodes`, and `movie_details`. Does *not* own
//! automated missing/upgrade searches (`acquisition`) or rollup maintenance (`marquee_db::rollups`).
//! Invariants: SQL pre-filtering restricts to monitored targets with missing/unmet rollups before
//! episode expansion and unreleased-date filtering.

use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use chrono::Utc;
use marquee_db::entities::{media_items, movie_details, version_targets};
use marquee_domain::{EpisodeId, LibraryId, MediaItemId, MediaType, VersionTargetId};
use sea_orm::sea_query::{Expr, ExprTrait, Query};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

use super::types::{WantedFilter, WantedItemView, WantedPageResponse};
use super::{
    MAX_PAGE_NUMBER, ReadModelService, fetch_episodes_by_ids, fetch_media_items_by_ids,
    fetch_movie_details_by_item_ids, fetch_vte_by_targets,
};
use crate::error::CoreError;

impl ReadModelService {
    pub async fn wanted_missing(
        &self,
        filter: WantedFilter,
    ) -> Result<WantedPageResponse, CoreError> {
        let Some(allowed_types) = resolve_allowed_media_types(&filter) else {
            return Ok(empty_wanted_response(&filter));
        };

        let conn = self.db.read().conn();
        let today = Utc::now().date_naive().format("%Y-%m-%d").to_string();

        // Filter to only monitored targets that actually have missing content in SQL so we do not
        // pull thousands of complete targets into memory.
        let mut eligible_subquery = Query::select();
        eligible_subquery
            .column((version_targets::Entity, version_targets::Column::Id))
            .from(version_targets::Entity)
            .inner_join(
                media_items::Entity,
                Expr::col((media_items::Entity, media_items::Column::Id))
                    .equals((version_targets::Entity, version_targets::Column::MediaItemId)),
            )
            .and_where(
                Expr::col((version_targets::Entity, version_targets::Column::Monitored)).eq(true),
            )
            .and_where(
                Expr::col((
                    version_targets::Entity,
                    version_targets::Column::MissingMonitoredCount,
                ))
                .gt(0)
                .or(
                    Expr::col((media_items::Entity, media_items::Column::MediaType))
                        .eq(MediaType::Movie.as_str())
                        .and(
                            Expr::col((version_targets::Entity, version_targets::Column::FileCount))
                                .eq(0),
                        ),
                ),
            );
        if let Some(lib_id) = filter.library_id {
            eligible_subquery.and_where(
                Expr::col((version_targets::Entity, version_targets::Column::LibraryId))
                    .eq(lib_id.as_i64()),
            );
        }
        if let Some(ref types) = allowed_types {
            eligible_subquery.and_where(
                Expr::col((media_items::Entity, media_items::Column::MediaType))
                    .is_in(types.iter().map(|m| m.as_str())),
            );
        }

        let targets = version_targets::Entity::find()
            .filter(version_targets::Column::Id.in_subquery(eligible_subquery))
            .all(conn)
            .await?;
        if targets.is_empty() {
            return Ok(empty_wanted_response(&filter));
        }

        let item_ids: Vec<i64> = targets
            .iter()
            .map(|t| t.media_item_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let item_map = fetch_media_items_by_ids(conn, &item_ids).await?;
        let movie_item_ids: Vec<i64> = item_map
            .values()
            .filter(|m| m.media_type == MediaType::Movie.as_str())
            .map(|m| m.id)
            .collect();
        let md_map = if !filter.include_unreleased && !movie_item_ids.is_empty() {
            fetch_movie_details_by_item_ids(conn, &movie_item_ids).await?
        } else {
            HashMap::new()
        };

        let mut results: Vec<WantedItemView> = Vec::new();
        let mut episodic_target_ids: Vec<i64> = Vec::new();
        let mut target_map: HashMap<i64, version_targets::Model> = HashMap::new();

        for t in targets {
            let Some(item) = item_map.get(&t.media_item_id) else {
                continue;
            };
            let mt = MediaType::from_str(&item.media_type).unwrap_or(MediaType::Movie);
            if mt == MediaType::Movie {
                if t.file_count == 0 {
                    if !filter.include_unreleased
                        && is_movie_unreleased(item, md_map.get(&item.id), &today)
                    {
                        continue;
                    }
                    results.push(WantedItemView {
                        version_target_id: VersionTargetId::new(t.id),
                        media_item_id: MediaItemId::new(item.id),
                        library_id: LibraryId::new(t.library_id),
                        media_type: mt,
                        title: item.title.clone(),
                        year: item.year,
                        poster_url: item.poster_url.clone(),
                        poster_rev: None,
                        episode_id: None,
                        season_number: None,
                        episode_number: None,
                        episode_title: None,
                        air_date: None,
                        best_resolution: t.best_resolution.clone(),
                        cutoff_met: t.cutoff_met,
                    });
                }
            } else if t.missing_monitored_count > 0 {
                episodic_target_ids.push(t.id);
                target_map.insert(t.id, t);
            }
        }

        if !episodic_target_ids.is_empty() {
            let vte_rows = fetch_vte_by_targets(conn, &episodic_target_ids, false, None).await?;
            let ep_ids: Vec<i64> = vte_rows
                .iter()
                .map(|r| r.episode_id)
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            if !ep_ids.is_empty() {
                let ep_map = fetch_episodes_by_ids(conn, &ep_ids).await?;

                for vte in vte_rows {
                    let (Some(target), Some(ep)) = (
                        target_map.get(&vte.version_target_id),
                        ep_map.get(&vte.episode_id),
                    ) else {
                        continue;
                    };
                    if !filter.include_unreleased {
                        match ep.air_date.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                            None => continue, // TBA episode
                            Some(d) if d > today.as_str() => continue,
                            _ => {}
                        }
                    }
                    let Some(item) = item_map.get(&target.media_item_id) else {
                        continue;
                    };
                    let mt = MediaType::from_str(&item.media_type).unwrap_or(MediaType::Series);
                    results.push(WantedItemView {
                        version_target_id: VersionTargetId::new(target.id),
                        media_item_id: MediaItemId::new(item.id),
                        library_id: LibraryId::new(target.library_id),
                        media_type: mt,
                        title: item.title.clone(),
                        year: item.year,
                        poster_url: item.poster_url.clone(),
                        poster_rev: None,
                        episode_id: Some(EpisodeId::new(ep.id)),
                        season_number: Some(ep.season_number),
                        episode_number: Some(ep.episode_number),
                        episode_title: ep.title.clone(),
                        air_date: ep.air_date.clone(),
                        best_resolution: target.best_resolution.clone(),
                        cutoff_met: vte.cutoff_met,
                    });
                }
            }
        }

        results.sort_by(|a, b| {
            b.air_date
                .cmp(&a.air_date)
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
                .then_with(|| a.season_number.cmp(&b.season_number))
                .then_with(|| a.episode_number.cmp(&b.episode_number))
        });

        let mut page = paginate_wanted(results, &filter);
        attach_wanted_poster_revs(conn, &mut page.items).await;
        Ok(page)
    }

    pub async fn wanted_cutoff(
        &self,
        filter: WantedFilter,
    ) -> Result<WantedPageResponse, CoreError> {
        let Some(allowed_types) = resolve_allowed_media_types(&filter) else {
            return Ok(empty_wanted_response(&filter));
        };

        let conn = self.db.read().conn();

        let mut target_q = version_targets::Entity::find()
            .filter(version_targets::Column::Monitored.eq(true))
            .filter(version_targets::Column::FileCount.gt(0))
            .filter(version_targets::Column::CutoffMet.eq(false));
        if let Some(lib_id) = filter.library_id {
            target_q = target_q.filter(version_targets::Column::LibraryId.eq(lib_id.as_i64()));
        }
        if let Some(ref types) = allowed_types {
            let mut mt_sub = Query::select();
            mt_sub
                .column(media_items::Column::Id)
                .from(media_items::Entity)
                .and_where(
                    Expr::col(media_items::Column::MediaType)
                        .is_in(types.iter().map(|m| m.as_str())),
                );
            target_q = target_q.filter(version_targets::Column::MediaItemId.in_subquery(mt_sub));
        }

        let targets = target_q.all(conn).await?;
        if targets.is_empty() {
            return Ok(empty_wanted_response(&filter));
        }

        let item_ids: Vec<i64> = targets
            .iter()
            .map(|t| t.media_item_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let item_map = fetch_media_items_by_ids(conn, &item_ids).await?;

        let mut results: Vec<WantedItemView> = Vec::new();
        let mut episodic_target_ids: Vec<i64> = Vec::new();
        let mut target_map: HashMap<i64, version_targets::Model> = HashMap::new();

        for t in targets {
            let Some(item) = item_map.get(&t.media_item_id) else {
                continue;
            };
            let mt = MediaType::from_str(&item.media_type).unwrap_or(MediaType::Movie);
            if mt == MediaType::Movie {
                results.push(WantedItemView {
                    version_target_id: VersionTargetId::new(t.id),
                    media_item_id: MediaItemId::new(item.id),
                    library_id: LibraryId::new(t.library_id),
                    media_type: mt,
                    title: item.title.clone(),
                    year: item.year,
                    poster_url: item.poster_url.clone(),
                    poster_rev: None,
                    episode_id: None,
                    season_number: None,
                    episode_number: None,
                    episode_title: None,
                    air_date: None,
                    best_resolution: t.best_resolution.clone(),
                    cutoff_met: false,
                });
            } else {
                episodic_target_ids.push(t.id);
                target_map.insert(t.id, t);
            }
        }

        if !episodic_target_ids.is_empty() {
            let vte_rows =
                fetch_vte_by_targets(conn, &episodic_target_ids, true, Some(false)).await?;
            let ep_ids: Vec<i64> = vte_rows
                .iter()
                .map(|r| r.episode_id)
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            if !ep_ids.is_empty() {
                let ep_map = fetch_episodes_by_ids(conn, &ep_ids).await?;
                for vte in vte_rows {
                    let (Some(target), Some(ep)) = (
                        target_map.get(&vte.version_target_id),
                        ep_map.get(&vte.episode_id),
                    ) else {
                        continue;
                    };
                    let Some(item) = item_map.get(&target.media_item_id) else {
                        continue;
                    };
                    let mt = MediaType::from_str(&item.media_type).unwrap_or(MediaType::Series);
                    results.push(WantedItemView {
                        version_target_id: VersionTargetId::new(target.id),
                        media_item_id: MediaItemId::new(item.id),
                        library_id: LibraryId::new(target.library_id),
                        media_type: mt,
                        title: item.title.clone(),
                        year: item.year,
                        poster_url: item.poster_url.clone(),
                        poster_rev: None,
                        episode_id: Some(EpisodeId::new(ep.id)),
                        season_number: Some(ep.season_number),
                        episode_number: Some(ep.episode_number),
                        episode_title: ep.title.clone(),
                        air_date: ep.air_date.clone(),
                        best_resolution: target.best_resolution.clone(),
                        cutoff_met: false,
                    });
                }
            }
        }

        results.sort_by(|a, b| {
            a.title
                .to_lowercase()
                .cmp(&b.title.to_lowercase())
                .then_with(|| a.season_number.cmp(&b.season_number))
                .then_with(|| a.episode_number.cmp(&b.episode_number))
        });

        let mut page = paginate_wanted(results, &filter);
        attach_wanted_poster_revs(conn, &mut page.items).await;
        Ok(page)
    }
}

async fn attach_wanted_poster_revs(
    conn: &sea_orm::DatabaseConnection,
    items: &mut [WantedItemView],
) {
    let media_ids: Vec<i64> = items.iter().map(|i| i.media_item_id.as_i64()).collect();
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
    if let Some(ref list) = filter.media_types
        && !list.is_empty()
    {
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

fn paginate_wanted(items: Vec<WantedItemView>, filter: &WantedFilter) -> WantedPageResponse {
    let total = items.len() as u64;
    let page = filter.page.unwrap_or(1).clamp(1, MAX_PAGE_NUMBER);
    let page_size = filter.page_size.unwrap_or(50).clamp(1, 200);
    let offset_u64 = (page - 1).saturating_mul(page_size);
    let offset = usize::try_from(offset_u64).unwrap_or(usize::MAX);
    let page_items: Vec<WantedItemView> = items
        .into_iter()
        .skip(offset)
        .take(page_size as usize)
        .collect();
    let has_more = offset_u64.saturating_add(page_items.len() as u64) < total;
    WantedPageResponse {
        items: page_items,
        total,
        page,
        page_size,
        has_more,
    }
}

fn is_movie_unreleased(
    item: &media_items::Model,
    details: Option<&movie_details::Model>,
    today: &str,
) -> bool {
    if let Some(md) = details {
        let dates = [
            md.digital_release_date.as_deref(),
            md.physical_release_date.as_deref(),
            md.in_cinemas_date.as_deref(),
        ];
        let known_dates: Vec<&str> = dates
            .into_iter()
            .flatten()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if !known_dates.is_empty() {
            return known_dates.into_iter().all(|d| d > today);
        }
    }
    let st = item.status.trim().to_ascii_lowercase();
    matches!(st.as_str(), "announced" | "tba" | "in_production" | "planned")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paginate_wanted_handles_extreme_page_without_overflow() {
        let res = paginate_wanted(
            Vec::new(),
            &WantedFilter {
                page: Some(u64::MAX),
                page_size: Some(200),
                ..Default::default()
            },
        );
        assert_eq!(res.page, MAX_PAGE_NUMBER);
        assert_eq!(res.page_size, 200);
        assert!(res.items.is_empty());
        assert!(!res.has_more);
    }

    #[test]
    fn resolve_allowed_media_types_intersects_single_and_multi_filters() {
        let empty = resolve_allowed_media_types(&WantedFilter {
            media_type: Some(MediaType::Movie),
            media_types: Some(vec![MediaType::Series, MediaType::Anime]),
            ..Default::default()
        });
        assert!(empty.is_none());

        let matched = resolve_allowed_media_types(&WantedFilter {
            media_type: Some(MediaType::Anime),
            media_types: Some(vec![MediaType::Series, MediaType::Anime]),
            ..Default::default()
        });
        assert_eq!(matched, Some(Some(vec![MediaType::Anime])));
    }
}
