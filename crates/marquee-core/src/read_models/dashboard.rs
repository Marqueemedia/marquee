//! Strictly read-only (`ReadDb`) dashboard summary aggregation.
//!
//! Owns `ReadModelService::dashboard`, aggregating library/media/target/file counts, missing and
//! cutoff-unmet rollups, active downloads, recent activity, and 7-day upcoming calendar entries.
//! Does *not* own rollup recomputation (`marquee_db::rollups`) or calendar date queries (`read_models::calendar`).
//! Invariants: raw aggregate SQL uses `CAST(... AS BIGINT)` for dual SQLite/PostgreSQL parity.

use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use chrono::{Duration, Utc};
use marquee_db::entities::{activity_history, libraries, tracked_downloads};
use marquee_domain::{ActivityEventType, ActivityHistoryId, MediaItemId, VersionTargetId};
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, Statement,
};

use super::types::{DashboardRecentActivity, DashboardSummary};
use super::{ReadModelService, fetch_media_items_by_ids};
use crate::error::CoreError;

impl ReadModelService {
    pub async fn dashboard(&self) -> Result<DashboardSummary, CoreError> {
        let conn = self.db.read().conn();
        let backend = conn.get_database_backend();

        let total_libraries = libraries::Entity::find().count(conn).await?;

        let item_agg = conn
            .query_one_raw(Statement::from_string(
                backend,
                "SELECT \
                    CAST(COALESCE(SUM(CASE WHEN media_type = 'movie' THEN 1 ELSE 0 END), 0) AS BIGINT) AS total_movies, \
                    CAST(COALESCE(SUM(CASE WHEN media_type = 'series' THEN 1 ELSE 0 END), 0) AS BIGINT) AS total_series, \
                    CAST(COALESCE(SUM(CASE WHEN media_type = 'anime' THEN 1 ELSE 0 END), 0) AS BIGINT) AS total_anime \
                 FROM media_items",
            ))
            .await?;

        let (total_movies, total_series, total_anime) = if let Some(row) = item_agg {
            (
                row.try_get_by_index::<i64>(0).unwrap_or(0).max(0) as u64,
                row.try_get_by_index::<i64>(1).unwrap_or(0).max(0) as u64,
                row.try_get_by_index::<i64>(2).unwrap_or(0).max(0) as u64,
            )
        } else {
            (0, 0, 0)
        };

        let target_agg = conn
            .query_one_raw(Statement::from_string(
                backend,
                "SELECT \
                    CAST(COUNT(*) AS BIGINT) AS total_targets, \
                    CAST(COALESCE(SUM(vt.file_count), 0) AS BIGINT) AS total_files, \
                    CAST(COALESCE(SUM(vt.total_size_bytes), 0) AS BIGINT) AS total_size_bytes, \
                    CAST(COALESCE(SUM(CASE WHEN vt.monitored = TRUE AND mi.media_type = 'movie' AND vt.file_count = 0 THEN 1 ELSE 0 END), 0) AS BIGINT) AS missing_movies, \
                    CAST(COALESCE(SUM(CASE WHEN vt.monitored = TRUE AND mi.media_type <> 'movie' AND vt.missing_monitored_count > 0 THEN vt.missing_monitored_count ELSE 0 END), 0) AS BIGINT) AS missing_episodes, \
                    CAST(COALESCE(SUM(CASE WHEN vt.monitored = TRUE AND vt.file_count > 0 AND vt.cutoff_met = FALSE AND (mi.media_type = 'movie' OR EXISTS (SELECT 1 FROM version_target_episodes vte WHERE vte.version_target_id = vt.id AND vte.monitored = TRUE AND vte.has_file = TRUE AND vte.cutoff_met = FALSE)) THEN 1 ELSE 0 END), 0) AS BIGINT) AS cutoff_unmet \
                 FROM version_targets vt \
                 LEFT JOIN media_items mi ON mi.id = vt.media_item_id",
            ))
            .await?;

        let (
            total_targets,
            total_files,
            total_size_bytes,
            missing_monitored_movies,
            missing_monitored_episodes,
            cutoff_unmet_targets,
        ) = if let Some(row) = target_agg {
            (
                row.try_get_by_index::<i64>(0).unwrap_or(0).max(0) as u64,
                row.try_get_by_index::<i64>(1).unwrap_or(0),
                row.try_get_by_index::<i64>(2).unwrap_or(0),
                row.try_get_by_index::<i64>(3).unwrap_or(0).max(0) as u64,
                row.try_get_by_index::<i64>(4).unwrap_or(0).max(0) as u64,
                row.try_get_by_index::<i64>(5).unwrap_or(0).max(0) as u64,
            )
        } else {
            (0, 0, 0, 0, 0, 0)
        };

        let active_downloads = tracked_downloads::Entity::find()
            .filter(
                tracked_downloads::Column::State
                    .is_not_in(["imported", "failed", "ignored", "removed"]),
            )
            .count(conn)
            .await?;

        let recent_rows = activity_history::Entity::find()
            .order_by_desc(activity_history::Column::CreatedAt)
            .order_by_desc(activity_history::Column::Id)
            .limit(10)
            .all(conn)
            .await?;

        let recent_item_ids: Vec<i64> = recent_rows
            .iter()
            .filter_map(|r| r.media_item_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let item_map = if recent_item_ids.is_empty() {
            HashMap::new()
        } else {
            fetch_media_items_by_ids(conn, &recent_item_ids).await?
        };

        let recent_activity = recent_rows
            .into_iter()
            .map(|r| {
                let title = r
                    .media_item_id
                    .and_then(|mid| item_map.get(&mid))
                    .map(|m| m.title.clone())
                    .or_else(|| (!r.source_title.is_empty()).then_some(r.source_title));
                DashboardRecentActivity {
                    id: ActivityHistoryId::new(r.id),
                    event_type: ActivityEventType::from_str(&r.event_type)
                        .unwrap_or(ActivityEventType::Imported),
                    media_item_id: r.media_item_id.map(MediaItemId::new),
                    version_target_id: r.version_target_id.map(VersionTargetId::new),
                    title,
                    quality_tier: r.quality,
                    created_at: r.created_at.with_timezone(&Utc),
                }
            })
            .collect();

        let today = Utc::now().date_naive();
        let next_week = today + Duration::days(7);
        let upcoming = self.calendar(today, next_week, false).await?;

        Ok(DashboardSummary {
            total_libraries,
            total_movies,
            total_series,
            total_anime,
            total_targets,
            total_files,
            total_size_bytes,
            missing_monitored_movies,
            missing_monitored_episodes,
            cutoff_unmet_targets,
            active_downloads,
            recent_activity,
            upcoming,
        })
    }
}
