//! Read-only episode queries (`list_episodes`, `get_episode`) with attached file metadata.
//!
//! Owns hydrated episode views across `episodes`, `seasons`, `version_target_episodes`, and
//! `media_files`. Does *not* mutate episode rows (`episodes::sync`, `episodes::file_links`).
//! Invariant: executes exclusively against `ReadDb` using bounded subqueries.

use std::collections::HashMap;

use chrono::Utc;
use marquee_db::entities::{
    episodes, media_file_episodes, media_files,
    version_target_episodes, version_targets,
};
use marquee_domain::{
    EpisodeId, MediaFileId, MediaItemId, SeasonId, VersionTargetId,
};
use marquee_db::{PageRequest, Paginated};
use sea_orm::sea_query::{ExprTrait, Query};
use sea_orm::{
    ColumnTrait, Condition, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect,
};

use crate::catalog::CatalogService;
use crate::catalog::types::{
    EpisodeDetailView, EpisodeListFilter,
};
use crate::error::CoreError;


impl CatalogService {
    pub async fn list_episodes(
        &self,
        filter: EpisodeListFilter,
        page: PageRequest,
    ) -> Result<Paginated<EpisodeDetailView>, CoreError> {
        let conn = self.db.read().conn();
        let norm = page.normalized();
        let mut cond = Condition::all();

        let target_id_raw = filter.version_target_id.map(VersionTargetId::as_i64);
        let mut effective_media_item_id = filter.media_item_id.map(MediaItemId::as_i64);

        if let Some(tid) = target_id_raw {
            let Some(target) = version_targets::Entity::find_by_id(tid).one(conn).await? else {
                return Ok(Paginated::new(Vec::new(), norm, 0));
            };
            if let Some(mid) = effective_media_item_id
                && mid != target.media_item_id
            {
                return Ok(Paginated::new(Vec::new(), norm, 0));
            }
            effective_media_item_id = Some(target.media_item_id);
        }

        if let Some(mid) = effective_media_item_id {
            cond = cond.add(episodes::Column::MediaItemId.eq(mid));
        }
        if let Some(season_num) = filter.season_number {
            cond = cond.add(episodes::Column::SeasonNumber.eq(season_num));
        }
        if let Some(from) = filter
            .air_date_from
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cond = cond.add(episodes::Column::AirDate.gte(from));
        }
        if let Some(to) = filter
            .air_date_to
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cond = cond.add(episodes::Column::AirDate.lte(to));
        }

        if filter.monitored.is_some() || filter.has_file.is_some() {
            let mut vte_sub = Query::select();
            vte_sub
                .column(version_target_episodes::Column::EpisodeId)
                .from(version_target_episodes::Entity);
            if let Some(tid) = target_id_raw {
                vte_sub.and_where(
                    sea_orm::sea_query::Expr::col(version_target_episodes::Column::VersionTargetId)
                        .eq(tid),
                );
            }
            if let Some(monitored) = filter.monitored {
                vte_sub.and_where(
                    sea_orm::sea_query::Expr::col(version_target_episodes::Column::Monitored)
                        .eq(monitored),
                );
            }
            if let Some(has_file) = filter.has_file {
                vte_sub.and_where(
                    sea_orm::sea_query::Expr::col(version_target_episodes::Column::HasFile)
                        .eq(has_file),
                );
            }
            cond = cond.add(episodes::Column::Id.in_subquery(vte_sub));
        }

        let total = episodes::Entity::find()
            .filter(cond.clone())
            .count(conn)
            .await?;
        let rows = episodes::Entity::find()
            .filter(cond)
            .order_by_asc(episodes::Column::MediaItemId)
            .order_by_asc(episodes::Column::SeasonNumber)
            .order_by_asc(episodes::Column::EpisodeNumber)
            .order_by_asc(episodes::Column::Id)
            .offset(norm.offset)
            .limit(norm.page_size)
            .all(conn)
            .await?;

        let mut vte_map: HashMap<i64, version_target_episodes::Model> = HashMap::new();
        let mut file_map: HashMap<i64, i64> = HashMap::new();
        if let Some(tid) = target_id_raw
            && !rows.is_empty()
        {
            let ep_ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
            let vtes = version_target_episodes::Entity::find()
                .filter(version_target_episodes::Column::VersionTargetId.eq(tid))
                .filter(version_target_episodes::Column::EpisodeId.is_in(ep_ids.clone()))
                .all(conn)
                .await?;
            for v in vtes {
                vte_map.insert(v.episode_id, v);
            }
            let subq = sea_orm::sea_query::Query::select()
                .column(media_files::Column::Id)
                .from(media_files::Entity)
                .and_where(media_files::Column::VersionTargetId.eq(tid))
                .to_owned();
            let links = media_file_episodes::Entity::find()
                .filter(media_file_episodes::Column::MediaFileId.in_subquery(subq))
                .filter(media_file_episodes::Column::EpisodeId.is_in(ep_ids))
                .order_by_asc(media_file_episodes::Column::MediaFileId)
                .all(conn)
                .await?;
            for link in links {
                file_map.entry(link.episode_id).or_insert(link.media_file_id);
            }
        }

        let items = rows
            .into_iter()
            .map(|r| {
                let vte = vte_map.get(&r.id);
                let fid = file_map.get(&r.id).copied().map(MediaFileId::new);
                EpisodeDetailView {
                    id: EpisodeId::new(r.id),
                    media_item_id: MediaItemId::new(r.media_item_id),
                    season_id: SeasonId::new(r.season_id),
                    season_number: r.season_number,
                    episode_number: r.episode_number,
                    tvdb_id: r.tvdb_id,
                    absolute_number: r.absolute_number,
                    scene_season_number: r.scene_season_number,
                    scene_episode_number: r.scene_episode_number,
                    scene_absolute_number: r.scene_absolute_number,
                    title: r.title,
                    overview: r.overview,
                    air_date: r.air_date,
                    air_timestamp: r.air_timestamp.map(|dt| dt.with_timezone(&Utc)),
                    runtime_mins: r.runtime_mins,
                    version_target_id: filter.version_target_id,
                    monitored: vte.map(|v| v.monitored),
                    has_file: vte.map(|v| v.has_file),
                    cutoff_met: vte.map(|v| v.cutoff_met),
                    media_file_id: fid,
                }
            })
            .collect();

        Ok(Paginated::new(items, norm, total))
    }

    pub async fn get_episode(
        &self,
        id: EpisodeId,
        version_target_id: Option<VersionTargetId>,
    ) -> Result<EpisodeDetailView, CoreError> {
        let conn = self.db.read().conn();
        let Some(r) = episodes::Entity::find_by_id(id.as_i64()).one(conn).await? else {
            return Err(CoreError::NotFound(format!(
                "Episode {} not found",
                id.as_i64()
            )));
        };

        let (monitored, has_file, cutoff_met, media_file_id) =
            if let Some(tid) = version_target_id {
                let vte = version_target_episodes::Entity::find()
                    .filter(version_target_episodes::Column::VersionTargetId.eq(tid.as_i64()))
                    .filter(version_target_episodes::Column::EpisodeId.eq(r.id))
                    .one(conn)
                    .await?;
                let subq = sea_orm::sea_query::Query::select()
                    .column(media_files::Column::Id)
                    .from(media_files::Entity)
                    .and_where(media_files::Column::VersionTargetId.eq(tid.as_i64()))
                    .to_owned();
                let fid = media_file_episodes::Entity::find()
                    .filter(media_file_episodes::Column::MediaFileId.in_subquery(subq))
                    .filter(media_file_episodes::Column::EpisodeId.eq(r.id))
                    .order_by_asc(media_file_episodes::Column::MediaFileId)
                    .one(conn)
                    .await?
                    .map(|l| MediaFileId::new(l.media_file_id));
                (
                    vte.as_ref().map(|v| v.monitored),
                    vte.as_ref().map(|v| v.has_file),
                    vte.as_ref().map(|v| v.cutoff_met),
                    fid,
                )
            } else {
                (None, None, None, None)
            };

        Ok(EpisodeDetailView {
            id: EpisodeId::new(r.id),
            media_item_id: MediaItemId::new(r.media_item_id),
            season_id: SeasonId::new(r.season_id),
            season_number: r.season_number,
            episode_number: r.episode_number,
            tvdb_id: r.tvdb_id,
            absolute_number: r.absolute_number,
            scene_season_number: r.scene_season_number,
            scene_episode_number: r.scene_episode_number,
            scene_absolute_number: r.scene_absolute_number,
            title: r.title,
            overview: r.overview,
            air_date: r.air_date,
            air_timestamp: r.air_timestamp.map(|dt| dt.with_timezone(&Utc)),
            runtime_mins: r.runtime_mins,
            version_target_id,
            monitored,
            has_file,
            cutoff_met,
            media_file_id,
        })
    }
}
