//! Series/anime season and episode synchronization, anime correlation, and file-episode mapping.
//!
//! Owns `sync_seasons_and_episodes`, `apply_anime_episode_correlation*`, `assign_file_episodes`,
//! and episode queries on `CatalogService`. Does *not* fetch remote series metadata (`catalog::refresh::series`).
//! Invariants: preserves existing PKs, backfills `version_target_episodes` per `monitor_preset`,
//! and recomputes `version_targets` rollups atomically inside the write transaction.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use marquee_db::entities::{
    episodes, media_file_episodes, media_files, media_items, seasons, series_details,
    version_target_episodes, version_targets,
};
use marquee_db::rollups::{
    load_domain_quality_profile_in_tx, recompute_target_rollups,
    recompute_target_rollups_with_options,
};
use marquee_domain::quality::{CompiledRuleset, QualityProfile};
use marquee_domain::{
    EpisodeId, EpisodeOrdering, MediaFileId, MediaItemId, MediaType, MonitorPreset,
    QualityProfileId, SeasonId, VersionTargetId,
};
use marquee_integrations::metadata::{
    AnimeCourAiring, AnimeCourContext, ShowEpisodeContext, XemEpisodeMapping,
    correlate_anime_episodes_detailed,
};
use marquee_db::{PageRequest, Paginated};
use sea_orm::sea_query::{ExprTrait, Query};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseTransaction, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, Set,
};

use super::{CATALOG_BATCH_CHUNK_SIZE, CatalogService};
use super::types::{
    EpisodeDetailView, EpisodeListFilter, EpisodeSyncSummary, UpsertEpisodeInput,
    UpsertSeasonInput, evaluate_monitor_preset,
};
use super::validation::{
    MAX_DATE_CHARS, MAX_IMAGE_URL_CHARS, MAX_TITLE_CHARS, clean_opt_len, clean_opt_text,
};
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::quality::{QualityService, load_compiled_ruleset_from_db};

impl CatalogService {
    /// Upsert seasons and episodes for a series/anime, preserving existing PKs, backfilling
    /// missing `version_target_episodes` using each target's `monitor_preset`, and recomputing
    /// `version_targets` rollups inside the same write transaction.
    pub async fn sync_seasons_and_episodes(
        &self,
        media_item_id: MediaItemId,
        seasons_in: Vec<UpsertSeasonInput>,
        quality: Option<&QualityService>,
    ) -> Result<EpisodeSyncSummary, CoreError> {
        let preloaded_ruleset = match quality {
            Some(qs) => Some(qs.compiled_ruleset().await?),
            None => None,
        };

        let now_utc = Utc::now();
        let summary = self
            .db
            .write_tx(|tx| {
                let seasons_in = seasons_in.clone();
                let preloaded_ruleset = preloaded_ruleset.clone();
                Box::pin(async move {
                    sync_seasons_and_episodes_in_tx(
                        tx,
                        media_item_id,
                        seasons_in,
                        preloaded_ruleset,
                        now_utc,
                        false,
                        false,
                    )
                    .await
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id,
            reason: "catalog.episodes_synced".to_string(),
        });

        Ok(summary)
    }

    pub async fn apply_anime_episode_correlation(
        &self,
        media_item_id: MediaItemId,
        xem_mappings: &[XemEpisodeMapping],
        cours: &[AnimeCourAiring],
    ) -> Result<usize, CoreError> {
        let single_seasonless = cours.len() == 1
            && cours[0].season_tmdb.is_none()
            && cours[0].season_tvdb.is_none();
        let cour_contexts: Vec<AnimeCourContext> = cours
            .iter()
            .map(|c| AnimeCourContext {
                anilist_id: c.anilist_id,
                season_tmdb: c.season_tmdb,
                season_tvdb: c.season_tvdb,
                episode_count: None,
                next_airing: c.next_airing.clone(),
                verified_season_one: single_seasonless,
            })
            .collect();
        self.apply_anime_episode_correlation_detailed(
            media_item_id,
            xem_mappings,
            &cour_contexts,
            None,
        )
        .await
    }

    pub async fn apply_anime_episode_correlation_detailed(
        &self,
        media_item_id: MediaItemId,
        xem_mappings: &[XemEpisodeMapping],
        cours: &[AnimeCourContext],
        ordering_override: Option<EpisodeOrdering>,
    ) -> Result<usize, CoreError> {
        let updated_count = self
            .db
            .write_tx(|tx| {
                let xem_mappings = xem_mappings.to_vec();
                let cours = cours.to_vec();
                Box::pin(async move {
                    let (updates, _) = apply_anime_episode_correlation_in_tx(
                        tx,
                        media_item_id,
                        &xem_mappings,
                        &cours,
                        ordering_override,
                    )
                    .await?;
                    Ok::<_, CoreError>(updates)
                })
            })
            .await?;

        if updated_count > 0 {
            self.events.publish(DomainEvent::MediaUpdated {
                media_item_id,
                reason: "catalog.anime_correlated".to_string(),
            });
        }
        Ok(updated_count)
    }

    pub async fn assign_file_episodes(
        &self,
        file_id: MediaFileId,
        episode_ids: Vec<EpisodeId>,
    ) -> Result<(), CoreError> {
        if episode_ids.len() > 50 {
            return Err(CoreError::validation(
                "Cannot assign more than 50 episodes to a single file",
                Some("episode_ids"),
            ));
        }

        let unique_ep_ids: Vec<i64> = episode_ids
            .into_iter()
            .map(EpisodeId::as_i64)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let media_item_id = self
            .db
            .write_tx(|tx| {
                let unique_ep_ids = unique_ep_ids.clone();
                Box::pin(async move {
                    let file = media_files::Entity::find_by_id(file_id.as_i64())
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Media file {file_id} not found"))
                        })?;
                    let target = version_targets::Entity::find_by_id(file.version_target_id)
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!(
                                "Version target {} not found",
                                file.version_target_id
                            ))
                        })?;
                    let item = media_items::Entity::find_by_id(target.media_item_id)
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!(
                                "Media item {} not found",
                                target.media_item_id
                            ))
                        })?;
                    if item.media_type == MediaType::Movie.as_str() {
                        return Err(CoreError::validation(
                            "Cannot assign episodes to a movie file",
                            Some("file_id"),
                        ));
                    }

                    if !unique_ep_ids.is_empty() {
                        let eps = episodes::Entity::find()
                            .filter(episodes::Column::Id.is_in(unique_ep_ids.clone()))
                            .filter(episodes::Column::MediaItemId.eq(target.media_item_id))
                            .all(tx)
                            .await?;
                        if eps.len() != unique_ep_ids.len() {
                            return Err(CoreError::validation(
                                "One or more episodes do not belong to this media item",
                                Some("episode_ids"),
                            ));
                        }
                    }

                    media_file_episodes::Entity::delete_many()
                        .filter(media_file_episodes::Column::MediaFileId.eq(file.id))
                        .exec(tx)
                        .await?;

                    if !unique_ep_ids.is_empty() {
                        let links: Vec<media_file_episodes::ActiveModel> = unique_ep_ids
                            .into_iter()
                            .map(|ep_id| media_file_episodes::ActiveModel {
                                media_file_id: Set(file.id),
                                episode_id: Set(ep_id),
                            })
                            .collect();
                        media_file_episodes::Entity::insert_many(links)
                            .exec(tx)
                            .await?;
                    }

                    let (profile, ruleset) = if let Some(pid) = target.quality_profile_id {
                        let profile =
                            load_domain_quality_profile_in_tx(tx, QualityProfileId::new(pid))
                                .await?;
                        let ruleset = if profile.is_some() {
                            Some(load_compiled_ruleset_from_db(tx).await?)
                        } else {
                            None
                        };
                        (profile, ruleset)
                    } else {
                        (None, None)
                    };
                    recompute_target_rollups(
                        tx,
                        VersionTargetId::new(target.id),
                        profile.as_ref(),
                        ruleset.as_ref(),
                    )
                    .await?;

                    Ok::<i64, CoreError>(target.media_item_id)
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: MediaItemId::new(media_item_id),
            reason: "file_episodes_assigned".to_string(),
        });

        Ok(())
    }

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
            let target_file_ids: Vec<i64> = media_files::Entity::find()
                .filter(media_files::Column::VersionTargetId.eq(tid))
                .select_only()
                .column(media_files::Column::Id)
                .into_tuple()
                .all(conn)
                .await?;
            if !target_file_ids.is_empty() {
                let links = media_file_episodes::Entity::find()
                    .filter(media_file_episodes::Column::MediaFileId.is_in(target_file_ids))
                    .filter(media_file_episodes::Column::EpisodeId.is_in(ep_ids))
                    .all(conn)
                    .await?;
                for link in links {
                    file_map.entry(link.episode_id).or_insert(link.media_file_id);
                }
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
                let target_file_ids: Vec<i64> = media_files::Entity::find()
                    .filter(media_files::Column::VersionTargetId.eq(tid.as_i64()))
                    .select_only()
                    .column(media_files::Column::Id)
                    .into_tuple()
                    .all(conn)
                    .await?;
                let fid = if target_file_ids.is_empty() {
                    None
                } else {
                    media_file_episodes::Entity::find()
                        .filter(media_file_episodes::Column::MediaFileId.is_in(target_file_ids))
                        .filter(media_file_episodes::Column::EpisodeId.eq(r.id))
                        .one(conn)
                        .await?
                        .map(|l| MediaFileId::new(l.media_file_id))
                };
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

/// Shared transactional anime episode correlation used by both standalone calls and
/// atomic metadata refresh. Returns `(episodes_updated, air_timestamps_changed)`.
pub(super) async fn apply_anime_episode_correlation_in_tx(
    tx: &DatabaseTransaction,
    media_item_id: MediaItemId,
    xem_mappings: &[XemEpisodeMapping],
    cours: &[AnimeCourContext],
    ordering_override: Option<EpisodeOrdering>,
) -> Result<(usize, usize), CoreError> {
    let Some(_item) = media_items::Entity::find_by_id(media_item_id.as_i64())
        .one(tx)
        .await?
    else {
        return Err(CoreError::NotFound(format!(
            "Media item {} not found",
            media_item_id.as_i64()
        )));
    };
    let ep_rows = episodes::Entity::find()
        .filter(episodes::Column::MediaItemId.eq(media_item_id.as_i64()))
        .order_by_asc(episodes::Column::SeasonNumber)
        .order_by_asc(episodes::Column::EpisodeNumber)
        .all(tx)
        .await?;
    if ep_rows.is_empty() {
        return Ok((0, 0));
    }

    let ordering = match ordering_override {
        Some(ord) => ord,
        None => series_details::Entity::find_by_id(media_item_id.as_i64())
            .one(tx)
            .await?
            .and_then(|sd| sd.episode_ordering.parse::<EpisodeOrdering>().ok())
            .unwrap_or(EpisodeOrdering::TmdbAired),
    };

    let regular_seasons: BTreeSet<i32> = ep_rows
        .iter()
        .map(|e| e.season_number)
        .filter(|&s| s > 0)
        .collect();
    let adjusted_cours: Vec<AnimeCourContext> = cours
        .iter()
        .map(|c| {
            let mut cloned = c.clone();
            if cloned.verified_season_one && regular_seasons.len() > 1 {
                cloned.verified_season_one = false;
            }
            cloned
        })
        .collect();

    let contexts: Vec<ShowEpisodeContext> = ep_rows
        .iter()
        .map(|e| ShowEpisodeContext {
            season_number: e.season_number,
            episode_number: e.episode_number,
            existing_absolute: e.absolute_number,
            air_date: e.air_date.clone(),
            existing_air_timestamp: e.air_timestamp.map(|ts| ts.with_timezone(&Utc)),
        })
        .collect();

    let correlated =
        correlate_anime_episodes_detailed(&contexts, xem_mappings, &adjusted_cours, ordering);
    let mut by_pair: HashMap<(i32, i32), &episodes::Model> =
        HashMap::with_capacity(ep_rows.len());
    for row in &ep_rows {
        by_pair.insert((row.season_number, row.episode_number), row);
    }

    // Clear stale scene_* fields whenever a fresh non-empty XEM mapping set is applied.
    let replace_scene = !xem_mappings.is_empty();
    let mut updates = 0usize;
    let mut air_ts_changed = 0usize;
    for upd in correlated {
        let Some(&orig) = by_pair.get(&(upd.season_number, upd.episode_number)) else {
            continue;
        };
        let next_abs = upd.absolute_number.or(orig.absolute_number);
        let next_scene_s = if replace_scene {
            upd.scene_season
        } else {
            upd.scene_season.or(orig.scene_season_number)
        };
        let next_scene_e = if replace_scene {
            upd.scene_episode
        } else {
            upd.scene_episode.or(orig.scene_episode_number)
        };
        let next_scene_abs = if replace_scene {
            upd.scene_absolute
        } else {
            upd.scene_absolute.or(orig.scene_absolute_number)
        };
        let next_air = upd
            .air_timestamp
            .map(|ts| ts.fixed_offset())
            .or(orig.air_timestamp);

        if (
            orig.absolute_number,
            orig.scene_season_number,
            orig.scene_episode_number,
            orig.scene_absolute_number,
            orig.air_timestamp,
        ) != (
            next_abs,
            next_scene_s,
            next_scene_e,
            next_scene_abs,
            next_air,
        ) {
            if orig.air_timestamp != next_air {
                air_ts_changed += 1;
            }
            let mut active: episodes::ActiveModel = orig.clone().into();
            active.absolute_number = Set(next_abs);
            active.scene_season_number = Set(next_scene_s);
            active.scene_episode_number = Set(next_scene_e);
            active.scene_absolute_number = Set(next_scene_abs);
            active.air_timestamp = Set(next_air);
            active.update(tx).await?;
            updates += 1;
        }
    }

    Ok((updates, air_ts_changed))
}

/// Shared transactional implementation used by both `sync_seasons_and_episodes` and atomic
/// series metadata refresh / rematch.
pub(super) async fn sync_seasons_and_episodes_in_tx(
    tx: &DatabaseTransaction,
    media_item_id: MediaItemId,
    seasons_in: Vec<UpsertSeasonInput>,
    preloaded_ruleset: Option<Arc<CompiledRuleset>>,
    now_utc: DateTime<Utc>,
    prune_missing: bool,
    rescore_files: bool,
) -> Result<EpisodeSyncSummary, CoreError> {
    let Some(item) = media_items::Entity::find_by_id(media_item_id.as_i64())
        .one(tx)
        .await?
    else {
        return Err(CoreError::NotFound(format!(
            "Media item {} not found",
            media_item_id.as_i64()
        )));
    };
    if item.media_type == MediaType::Movie.as_str() {
        return Err(CoreError::validation(
            "Cannot sync seasons/episodes for a movie media item",
            Some("media_item_id"),
        ));
    }

    // Coalesce duplicate season_number / episode_number entries in caller input (last wins).
    let mut deduped_seasons: BTreeMap<i32, UpsertSeasonInput> = BTreeMap::new();
    for season_in in seasons_in {
        let entry = deduped_seasons
            .entry(season_in.season_number)
            .or_insert_with(|| UpsertSeasonInput {
                season_number: season_in.season_number,
                name: None,
                overview: None,
                poster_url: None,
                air_date: None,
                episodes: Vec::new(),
            });
        if season_in.name.is_some() || entry.name.is_none() {
            entry.name = season_in.name;
        }
        if season_in.overview.is_some() || entry.overview.is_none() {
            entry.overview = season_in.overview;
        }
        if season_in.poster_url.is_some() || entry.poster_url.is_none() {
            entry.poster_url = season_in.poster_url;
        }
        if season_in.air_date.is_some() || entry.air_date.is_none() {
            entry.air_date = season_in.air_date;
        }
        let mut ep_map: BTreeMap<i32, UpsertEpisodeInput> = entry
            .episodes
            .drain(..)
            .map(|e| (e.episode_number, e))
            .collect();
        for ep in season_in.episodes {
            ep_map.insert(ep.episode_number, ep);
        }
        entry.episodes = ep_map.into_values().collect();
    }

    let existing_seasons = seasons::Entity::find()
        .filter(seasons::Column::MediaItemId.eq(media_item_id.as_i64()))
        .all(tx)
        .await?;
    let mut season_by_num: HashMap<i32, seasons::Model> = existing_seasons
        .into_iter()
        .map(|s| (s.season_number, s))
        .collect();

    let existing_episodes = episodes::Entity::find()
        .filter(episodes::Column::MediaItemId.eq(media_item_id.as_i64()))
        .all(tx)
        .await?;
    let mut episode_by_key: HashMap<(i32, i32), episodes::Model> = existing_episodes
        .into_iter()
        .map(|e| ((e.season_number, e.episode_number), e))
        .collect();

    let mut seasons_upserted = 0usize;
    let mut episodes_upserted = 0usize;
    let mut new_episodes: Vec<episodes::ActiveModel> = Vec::new();
    let mut incoming_season_nums: BTreeSet<i32> = BTreeSet::new();
    let mut incoming_ep_keys: BTreeSet<(i32, i32)> = BTreeSet::new();

    for season_in in deduped_seasons.into_values() {
        incoming_season_nums.insert(season_in.season_number);
        let next_name = clean_opt_len(season_in.name, MAX_TITLE_CHARS);
        let next_overview = clean_opt_text(season_in.overview);
        let next_poster = clean_opt_len(season_in.poster_url, MAX_IMAGE_URL_CHARS);
        let next_air_date = clean_opt_len(season_in.air_date, MAX_DATE_CHARS);
        let season_row = if let Some(existing_s) = season_by_num.remove(&season_in.season_number) {
            let changed = existing_s.name != next_name
                || existing_s.overview != next_overview
                || existing_s.poster_url != next_poster
                || existing_s.air_date != next_air_date;
            let current = if changed {
                let mut active: seasons::ActiveModel = existing_s.into();
                active.name = Set(next_name);
                active.overview = Set(next_overview);
                active.poster_url = Set(next_poster);
                active.air_date = Set(next_air_date);
                active.update(tx).await?
            } else {
                existing_s
            };
            season_by_num.insert(current.season_number, current.clone());
            current
        } else {
            let inserted = seasons::ActiveModel {
                media_item_id: Set(media_item_id.as_i64()),
                season_number: Set(season_in.season_number),
                name: Set(next_name),
                overview: Set(next_overview),
                poster_url: Set(next_poster),
                air_date: Set(next_air_date),
                ..Default::default()
            }
            .insert(tx)
            .await?;
            season_by_num.insert(inserted.season_number, inserted.clone());
            inserted
        };
        seasons_upserted += 1;

        for ep_in in season_in.episodes {
            let air_ts = ep_in.air_timestamp.map(|ts| ts.fixed_offset());
            let next_title = clean_opt_len(ep_in.title, MAX_TITLE_CHARS);
            let next_ep_overview = clean_opt_text(ep_in.overview);
            let next_air_date = clean_opt_len(ep_in.air_date, MAX_DATE_CHARS);
            let ep_key = (season_in.season_number, ep_in.episode_number);
            incoming_ep_keys.insert(ep_key);
            if let Some(ep) = episode_by_key.remove(&ep_key) {
                let next_abs = ep_in.absolute_number.or(ep.absolute_number);
                let next_scene_s = ep_in.scene_season_number.or(ep.scene_season_number);
                let next_scene_e = ep_in.scene_episode_number.or(ep.scene_episode_number);
                let next_scene_abs = ep_in.scene_absolute_number.or(ep.scene_absolute_number);
                // Clear stale air_timestamp when an episode's air_date was rescheduled and
                // no fresh timestamp was provided.
                let next_air_ts = match air_ts {
                    Some(ts) => Some(ts),
                    None if next_air_date != ep.air_date => None,
                    None => ep.air_timestamp,
                };

                let changed = ep.season_id != season_row.id
                    || ep.absolute_number != next_abs
                    || ep.scene_season_number != next_scene_s
                    || ep.scene_episode_number != next_scene_e
                    || ep.scene_absolute_number != next_scene_abs
                    || ep.title != next_title
                    || ep.overview != next_ep_overview
                    || ep.air_date != next_air_date
                    || ep.air_timestamp != next_air_ts
                    || ep.runtime_mins != ep_in.runtime_mins;

                let current = if changed {
                    let mut active: episodes::ActiveModel = ep.into();
                    active.season_id = Set(season_row.id);
                    active.absolute_number = Set(next_abs);
                    active.scene_season_number = Set(next_scene_s);
                    active.scene_episode_number = Set(next_scene_e);
                    active.scene_absolute_number = Set(next_scene_abs);
                    active.title = Set(next_title);
                    active.overview = Set(next_ep_overview);
                    active.air_date = Set(next_air_date);
                    active.air_timestamp = Set(next_air_ts);
                    active.runtime_mins = Set(ep_in.runtime_mins);
                    active.update(tx).await?
                } else {
                    ep
                };
                episode_by_key.insert(ep_key, current);
                episodes_upserted += 1;
            } else {
                new_episodes.push(episodes::ActiveModel {
                    media_item_id: Set(media_item_id.as_i64()),
                    season_id: Set(season_row.id),
                    season_number: Set(season_in.season_number),
                    episode_number: Set(ep_in.episode_number),
                    absolute_number: Set(ep_in.absolute_number),
                    scene_season_number: Set(ep_in.scene_season_number),
                    scene_episode_number: Set(ep_in.scene_episode_number),
                    scene_absolute_number: Set(ep_in.scene_absolute_number),
                    title: Set(next_title),
                    overview: Set(next_ep_overview),
                    air_date: Set(next_air_date),
                    air_timestamp: Set(air_ts),
                    runtime_mins: Set(ep_in.runtime_mins),
                    ..Default::default()
                });
                episodes_upserted += 1;
            }
        }
    }

    if !new_episodes.is_empty() {
        for chunk in new_episodes.chunks(CATALOG_BATCH_CHUNK_SIZE) {
            episodes::Entity::insert_many(chunk.to_vec())
                .exec(tx)
                .await?;
        }
    }

    // Opt-in ghost episode & empty season pruning on error-free full season syncs:
    // never delete episodes that have linked media_file_episodes rows.
    if prune_missing {
        let stale_ep_ids: Vec<i64> = episode_by_key
            .iter()
            .filter(|(key, _)| !incoming_ep_keys.contains(key))
            .map(|(_, ep)| ep.id)
            .collect();
        if !stale_ep_ids.is_empty() {
            let mut linked_ep_ids: BTreeSet<i64> = BTreeSet::new();
            for chunk in stale_ep_ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
                let rows: Vec<i64> = media_file_episodes::Entity::find()
                    .select_only()
                    .column(media_file_episodes::Column::EpisodeId)
                    .filter(media_file_episodes::Column::EpisodeId.is_in(chunk.to_vec()))
                    .into_tuple()
                    .all(tx)
                    .await?;
                linked_ep_ids.extend(rows);
            }
            let deletable_ep_ids: Vec<i64> = stale_ep_ids
                .into_iter()
                .filter(|eid| !linked_ep_ids.contains(eid))
                .collect();
            for chunk in deletable_ep_ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
                version_target_episodes::Entity::delete_many()
                    .filter(version_target_episodes::Column::EpisodeId.is_in(chunk.to_vec()))
                    .exec(tx)
                    .await?;
                episodes::Entity::delete_many()
                    .filter(episodes::Column::Id.is_in(chunk.to_vec()))
                    .exec(tx)
                    .await?;
            }
        }

        let remaining_season_ids: BTreeSet<i64> = episodes::Entity::find()
            .select_only()
            .column(episodes::Column::SeasonId)
            .filter(episodes::Column::MediaItemId.eq(media_item_id.as_i64()))
            .into_tuple()
            .all(tx)
            .await?
            .into_iter()
            .collect();
        let deletable_season_ids: Vec<i64> = season_by_num
            .values()
            .filter(|s| {
                !incoming_season_nums.contains(&s.season_number)
                    && !remaining_season_ids.contains(&s.id)
            })
            .map(|s| s.id)
            .collect();
        for chunk in deletable_season_ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
            seasons::Entity::delete_many()
                .filter(seasons::Column::Id.is_in(chunk.to_vec()))
                .exec(tx)
                .await?;
        }
    }

    // Reconcile missing version_target_episodes and rollups for all targets on this item.
    let all_episodes = episodes::Entity::find()
        .filter(episodes::Column::MediaItemId.eq(media_item_id.as_i64()))
        .all(tx)
        .await?;
    let latest_season = all_episodes
        .iter()
        .map(|e| e.season_number)
        .filter(|&s| s > 0)
        .max();

    let targets = version_targets::Entity::find()
        .filter(version_targets::Column::MediaItemId.eq(media_item_id.as_i64()))
        .all(tx)
        .await?;
    let target_ids: Vec<i64> = targets.iter().map(|t| t.id).collect();

    // Batch-load existing version_target_episodes and linked media_file_episodes for all targets.
    let mut existing_vtes_by_target: HashMap<i64, BTreeSet<i64>> = HashMap::new();
    let mut linked_eps_by_target: HashMap<i64, BTreeSet<i64>> = HashMap::new();
    if !target_ids.is_empty() {
        for chunk in target_ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
            let vte_rows: Vec<(i64, i64)> = version_target_episodes::Entity::find()
                .select_only()
                .column(version_target_episodes::Column::VersionTargetId)
                .column(version_target_episodes::Column::EpisodeId)
                .filter(version_target_episodes::Column::VersionTargetId.is_in(chunk.to_vec()))
                .into_tuple()
                .all(tx)
                .await?;
            for (tid, eid) in vte_rows {
                existing_vtes_by_target.entry(tid).or_default().insert(eid);
            }

            let file_rows: Vec<(i64, i64)> = media_files::Entity::find()
                .select_only()
                .column(media_files::Column::Id)
                .column(media_files::Column::VersionTargetId)
                .filter(media_files::Column::VersionTargetId.is_in(chunk.to_vec()))
                .into_tuple()
                .all(tx)
                .await?;
            if !file_rows.is_empty() {
                let target_by_file: HashMap<i64, i64> = file_rows.iter().copied().collect();
                let fids: Vec<i64> = file_rows.into_iter().map(|(fid, _)| fid).collect();
                for fchunk in fids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
                    let mfe_rows: Vec<(i64, i64)> = media_file_episodes::Entity::find()
                        .select_only()
                        .column(media_file_episodes::Column::MediaFileId)
                        .column(media_file_episodes::Column::EpisodeId)
                        .filter(
                            media_file_episodes::Column::MediaFileId.is_in(fchunk.to_vec()),
                        )
                        .into_tuple()
                        .all(tx)
                        .await?;
                    for (fid, eid) in mfe_rows {
                        if let Some(&tid) = target_by_file.get(&fid) {
                            linked_eps_by_target.entry(tid).or_default().insert(eid);
                        }
                    }
                }
            }
        }
    }

    let ruleset = if let Some(rs) = preloaded_ruleset {
        Some(rs)
    } else if targets.iter().any(|t| t.quality_profile_id.is_some()) {
        Some(Arc::new(load_compiled_ruleset_from_db(tx).await?))
    } else {
        None
    };
    let mut profiles_cache: HashMap<i64, Option<QualityProfile>> = HashMap::new();

    let mut target_episodes_added = 0usize;
    let mut targets_recomputed = 0usize;

    for target in targets {
        let existing_vte_ids = existing_vtes_by_target.get(&target.id);
        let linked_eps = linked_eps_by_target.get(&target.id);
        let is_subsequent_sync = existing_vte_ids.is_some_and(|set| !set.is_empty());
        let monitor_new_items_none = is_subsequent_sync && target.monitor_new_items == "none";

        let preset = target
            .monitor_preset
            .parse::<MonitorPreset>()
            .unwrap_or(MonitorPreset::All);

        let mut new_vtes: Vec<version_target_episodes::ActiveModel> = Vec::new();
        for ep in &all_episodes {
            if existing_vte_ids.is_some_and(|set| set.contains(&ep.id)) {
                continue;
            }
            let has_file = linked_eps.is_some_and(|set| set.contains(&ep.id));
            let monitored = if monitor_new_items_none {
                false
            } else {
                evaluate_monitor_preset(
                    preset,
                    ep.season_number,
                    ep.episode_number,
                    ep.air_date.as_deref(),
                    ep.air_timestamp.map(|ts| ts.with_timezone(&Utc)),
                    has_file,
                    latest_season,
                    now_utc,
                )
            };
            new_vtes.push(version_target_episodes::ActiveModel {
                version_target_id: Set(target.id),
                episode_id: Set(ep.id),
                monitored: Set(monitored),
                has_file: Set(has_file),
                cutoff_met: Set(false),
            });
        }
        if !new_vtes.is_empty() {
            target_episodes_added += new_vtes.len();
            for chunk in new_vtes.chunks(CATALOG_BATCH_CHUNK_SIZE) {
                version_target_episodes::Entity::insert_many(chunk.to_vec())
                    .exec(tx)
                    .await?;
            }
        }

        let profile_opt = if let Some(pid) = target.quality_profile_id {
            if let Some(cached) = profiles_cache.get(&pid) {
                cached.as_ref()
            } else {
                let loaded =
                    load_domain_quality_profile_in_tx(tx, QualityProfileId::new(pid)).await?;
                profiles_cache.insert(pid, loaded);
                profiles_cache.get(&pid).and_then(|o| o.as_ref())
            }
        } else {
            None
        };
        recompute_target_rollups_with_options(
            tx,
            VersionTargetId::new(target.id),
            profile_opt,
            ruleset.as_deref(),
            rescore_files,
        )
        .await?;
        targets_recomputed += 1;
    }

    Ok(EpisodeSyncSummary {
        media_item_id,
        seasons_upserted,
        episodes_upserted,
        target_episodes_added,
        targets_recomputed,
    })
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use marquee_db::entities::{libraries, media_file_episodes, media_files, root_folders, version_targets};
    use marquee_domain::{EpisodeOrdering, MediaType, SeriesType};
    use marquee_integrations::metadata::{AniListNextAiring, AnimeCourContext, XemEpisodeMapping};

    use super::*;
    use crate::catalog::UpsertSeriesInput;
    use crate::events::EventBus;

    #[tokio::test]
    async fn sync_clears_stale_air_timestamp_and_prunes_unlinked_ghost_episodes_only() {
        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
        let catalog = CatalogService::new(db.clone(), EventBus::new());
        let show = catalog
            .upsert_series(UpsertSeriesInput {
                media_type: MediaType::Series,
                title: "Ghost Episode Show".to_string(),
                year: Some(2025),
                overview: None,
                status: Some("continuing".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: Some(45),
                content_rating: None,
                original_language: Some("en".to_string()),
                series_type: SeriesType::Standard,
                broadcast_type: None,
                network_name: None,
                episode_ordering: EpisodeOrdering::TmdbAired,
                tmdb_episode_group_id: None,
                external_ids: Vec::new(),
                aliases: Vec::new(),
                genres: Vec::new(),
                synced_now: false,
            })
            .await
            .unwrap();

        let old_ts = Utc.with_ymd_and_hms(2025, 5, 1, 20, 0, 0).unwrap();
        catalog
            .sync_seasons_and_episodes(
                show.id,
                vec![
                    UpsertSeasonInput {
                        season_number: 1,
                        name: Some("Season 1".to_string()),
                        overview: None,
                        poster_url: None,
                        air_date: Some("2025-05-01".to_string()),
                        episodes: vec![
                            UpsertEpisodeInput {
                                episode_number: 1,
                                absolute_number: Some(1),
                                scene_season_number: None,
                                scene_episode_number: None,
                                scene_absolute_number: None,
                                title: Some("Ep 1".to_string()),
                                overview: None,
                                air_date: Some("2025-05-01".to_string()),
                                air_timestamp: Some(old_ts),
                                runtime_mins: Some(45),
                            },
                            UpsertEpisodeInput {
                                episode_number: 2,
                                absolute_number: Some(2),
                                scene_season_number: None,
                                scene_episode_number: None,
                                scene_absolute_number: None,
                                title: Some("Ghost Unlinked".to_string()),
                                overview: None,
                                air_date: Some("2025-05-08".to_string()),
                                air_timestamp: None,
                                runtime_mins: Some(45),
                            },
                            UpsertEpisodeInput {
                                episode_number: 3,
                                absolute_number: Some(3),
                                scene_season_number: None,
                                scene_episode_number: None,
                                scene_absolute_number: None,
                                title: Some("Linked Protected".to_string()),
                                overview: None,
                                air_date: Some("2025-05-15".to_string()),
                                air_timestamp: None,
                                runtime_mins: Some(45),
                            },
                        ],
                    },
                    UpsertSeasonInput {
                        season_number: 2,
                        name: Some("Ghost Season 2".to_string()),
                        overview: None,
                        poster_url: None,
                        air_date: None,
                        episodes: vec![UpsertEpisodeInput {
                            episode_number: 1,
                            absolute_number: Some(4),
                            scene_season_number: None,
                            scene_episode_number: None,
                            scene_absolute_number: None,
                            title: Some("Ghost S2E1".to_string()),
                            overview: None,
                            air_date: None,
                            air_timestamp: None,
                            runtime_mins: None,
                        }],
                    },
                ],
                None,
            )
            .await
            .unwrap();

        // Link S01E03 to a media_file so pruning MUST keep it.
        let detail_before = catalog.get_item(show.id).await.unwrap();
        let ep3_id = detail_before.seasons[0].episodes[2].id.as_i64();
        let now = Utc::now().fixed_offset();
        db.write_tx(|tx| {
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("TV".to_string()),
                    media_type: Set("series".to_string()),
                    default_quality_profile_id: Set(None),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    default_use_season_folders: Set(true),
                    monitor_on_scan: Set(true),
                    scan_quality_profile_mode: Set("none".to_string()),
                    scan_quality_profile_id: Set(None),
                    scan_label_mode: Set("auto".to_string()),
                    scan_custom_label: Set(None),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set("/tv".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let vt = version_targets::ActiveModel {
                    media_item_id: Set(show.id.as_i64()),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("Ghost Episode Show".to_string()),
                    quality_profile_id: Set(None),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    edition: Set(None),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(true),
                    source_kind: Set("manual".to_string()),
                    routing_mode: Set("auto".to_string()),
                    routed_by_rule_id: Set(None),
                    file_count: Set(1),
                    total_size_bytes: Set(1000),
                    monitored_episode_count: Set(0),
                    available_episode_count: Set(0),
                    missing_monitored_count: Set(0),
                    best_resolution: Set(None),
                    best_hdr: Set(None),
                    cutoff_met: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let mf = media_files::ActiveModel {
                    version_target_id: Set(vt.id),
                    relative_path: Set("Season 01/S01E03.mkv".to_string()),
                    size_bytes: Set(1000),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_file_episodes::ActiveModel {
                    media_file_id: Set(mf.id),
                    episode_id: Set(ep3_id),
                }
                .insert(tx)
                .await?;
                Ok::<_, CoreError>(())
            })
        })
        .await
        .unwrap();

        // Resync with prune_missing = true: S01E01 rescheduled (air_date changed, air_ts = None),
        // S01E02 & S02 removed upstream.
        db.write_tx(|tx| {
            Box::pin(async move {
                sync_seasons_and_episodes_in_tx(
                    tx,
                    show.id,
                    vec![UpsertSeasonInput {
                        season_number: 1,
                        name: Some("Season 1".to_string()),
                        overview: None,
                        poster_url: None,
                        air_date: Some("2025-05-01".to_string()),
                        episodes: vec![UpsertEpisodeInput {
                            episode_number: 1,
                            absolute_number: Some(1),
                            scene_season_number: None,
                            scene_episode_number: None,
                            scene_absolute_number: None,
                            title: Some("Ep 1".to_string()),
                            overview: None,
                            air_date: Some("2025-05-10".to_string()),
                            air_timestamp: None,
                            runtime_mins: Some(45),
                        }],
                    }],
                    None,
                    Utc::now(),
                    true,
                    false,
                )
                .await
            })
        })
        .await
        .unwrap();

        let after = catalog.get_item(show.id).await.unwrap();
        // Empty stale Season 2 was pruned
        assert_eq!(after.seasons.len(), 1);
        assert_eq!(after.seasons[0].season_number, 1);
        // S01E02 was pruned; S01E01 + file-linked S01E03 remain
        let ep_nums: Vec<i32> = after.seasons[0]
            .episodes
            .iter()
            .map(|e| e.episode_number)
            .collect();
        assert_eq!(ep_nums, vec![1, 3]);
        // S01E01 stale air_timestamp was cleared on reschedule
        assert_eq!(after.seasons[0].episodes[0].air_date.as_deref(), Some("2025-05-10"));
        assert!(after.seasons[0].episodes[0].air_timestamp.is_none());
    }

    #[tokio::test]
    async fn anime_correlation_clears_stale_xem_scene_fields_and_updates_delayed_air_time() {
        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
        let catalog = CatalogService::new(db, EventBus::new());
        let anime = catalog
            .upsert_series(UpsertSeriesInput {
                media_type: MediaType::Anime,
                title: "Delayed Anime".to_string(),
                year: Some(2025),
                overview: None,
                status: Some("continuing".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: Some(24),
                content_rating: None,
                original_language: Some("ja".to_string()),
                series_type: SeriesType::Anime,
                broadcast_type: None,
                network_name: None,
                episode_ordering: EpisodeOrdering::TvdbAired,
                tmdb_episode_group_id: None,
                external_ids: Vec::new(),
                aliases: Vec::new(),
                genres: Vec::new(),
                synced_now: false,
            })
            .await
            .unwrap();

        let initial_ts = Utc.with_ymd_and_hms(2025, 4, 6, 14, 0, 0).unwrap();
        catalog
            .sync_seasons_and_episodes(
                anime.id,
                vec![UpsertSeasonInput {
                    season_number: 1,
                    name: Some("Season 1".to_string()),
                    overview: None,
                    poster_url: None,
                    air_date: Some("2025-04-06".to_string()),
                    episodes: vec![
                        UpsertEpisodeInput {
                            episode_number: 1,
                            absolute_number: Some(1),
                            scene_season_number: Some(2),
                            scene_episode_number: Some(99),
                            scene_absolute_number: Some(99),
                            title: Some("Ep 1".to_string()),
                            overview: None,
                            air_date: Some("2025-04-06".to_string()),
                            air_timestamp: Some(initial_ts),
                            runtime_mins: Some(24),
                        },
                        UpsertEpisodeInput {
                            episode_number: 2,
                            absolute_number: Some(2),
                            scene_season_number: Some(2),
                            scene_episode_number: Some(100),
                            scene_absolute_number: Some(100),
                            title: Some("Ep 2".to_string()),
                            overview: None,
                            air_date: Some("2025-04-13".to_string()),
                            air_timestamp: None,
                            runtime_mins: Some(24),
                        },
                    ],
                }],
                None,
            )
            .await
            .unwrap();

        // Fresh non-empty XEM set maps ONLY S01E02 -> scene S01E02 (so S01E01's stale scene_99 MUST clear!)
        let delayed_ts = Utc.with_ymd_and_hms(2025, 4, 7, 16, 30, 0).unwrap();
        catalog
            .apply_anime_episode_correlation_detailed(
                anime.id,
                &[XemEpisodeMapping {
                    tvdb_season: Some(1),
                    tvdb_episode: Some(2),
                    tvdb_absolute: Some(2),
                    scene_season: Some(1),
                    scene_episode: Some(2),
                    scene_absolute: Some(2),
                    anidb_season: None,
                    anidb_episode: None,
                    anidb_absolute: None,
                }],
                &[AnimeCourContext {
                    anilist_id: 12345,
                    season_tmdb: Some(1),
                    season_tvdb: Some(1),
                    episode_count: Some(12),
                    next_airing: Some(AniListNextAiring {
                        episode: 1,
                        airing_at: delayed_ts.timestamp(),
                    }),
                    verified_season_one: true,
                }],
                Some(EpisodeOrdering::TvdbAired),
            )
            .await
            .unwrap();

        let after = catalog.get_item(anime.id).await.unwrap();
        let ep1 = &after.seasons[0].episodes[0];
        let ep2 = &after.seasons[0].episodes[1];
        assert_eq!(ep1.scene_season_number, None);
        assert_eq!(ep1.scene_episode_number, None);
        assert_eq!(ep1.scene_absolute_number, None);
        assert_eq!(ep1.air_timestamp, Some(delayed_ts));
        assert_eq!(ep2.scene_season_number, Some(1));
        assert_eq!(ep2.scene_episode_number, Some(2));
    }
}
