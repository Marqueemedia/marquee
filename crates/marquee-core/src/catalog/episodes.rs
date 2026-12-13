use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use marquee_db::entities::{
    episodes, media_file_episodes, media_files, media_items, seasons, version_target_episodes,
    version_targets,
};
use marquee_db::rollups::{load_domain_quality_profile_in_tx, recompute_target_rollups};
use marquee_domain::quality::{CompiledRuleset, QualityProfile};
use marquee_domain::{
    EpisodeId, MediaFileId, MediaItemId, MediaType, MonitorPreset, QualityProfileId,
    VersionTargetId,
};
use marquee_integrations::metadata::{
    AnimeCourAiring, ShowEpisodeKey, XemEpisodeMapping, correlate_anime_episodes,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};

use super::{CATALOG_BATCH_CHUNK_SIZE, CatalogService};
use super::types::{
    EpisodeSyncSummary, UpsertEpisodeInput, UpsertSeasonInput, evaluate_monitor_preset,
};
use super::validation::{MAX_DATE_CHARS, MAX_TITLE_CHARS, clean_opt_len};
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
        let updated_count = self
            .db
            .write_tx(|tx| {
                let xem_mappings = xem_mappings.to_vec();
                let cours = cours.to_vec();
                Box::pin(async move {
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
                        return Ok(0usize);
                    }

                    let keys: Vec<ShowEpisodeKey> = ep_rows
                        .iter()
                        .map(|e| ShowEpisodeKey {
                            season_number: e.season_number,
                            episode_number: e.episode_number,
                            existing_absolute: e.absolute_number,
                            has_air_timestamp: e.air_timestamp.is_some(),
                        })
                        .collect();

                    let correlated = correlate_anime_episodes(&keys, &xem_mappings, &cours);
                    let mut by_pair: HashMap<(i32, i32), &episodes::Model> =
                        HashMap::with_capacity(ep_rows.len());
                    for row in &ep_rows {
                        by_pair.insert((row.season_number, row.episode_number), row);
                    }

                    let mut updates = 0usize;
                    for upd in correlated {
                        let Some(&orig) = by_pair.get(&(upd.season_number, upd.episode_number))
                        else {
                            continue;
                        };
                        let next_abs = upd.absolute_number.or(orig.absolute_number);
                        let next_scene_s = upd.scene_season.or(orig.scene_season_number);
                        let next_scene_e = upd.scene_episode.or(orig.scene_episode_number);
                        let next_scene_abs = upd.scene_absolute.or(orig.scene_absolute_number);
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
}

/// Shared transactional implementation used by both `sync_seasons_and_episodes` and atomic
/// series metadata refresh / rematch.
pub(super) async fn sync_seasons_and_episodes_in_tx(
    tx: &DatabaseTransaction,
    media_item_id: MediaItemId,
    seasons_in: Vec<UpsertSeasonInput>,
    preloaded_ruleset: Option<Arc<CompiledRuleset>>,
    now_utc: DateTime<Utc>,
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

    for season_in in deduped_seasons.into_values() {
        let next_name = clean_opt_len(season_in.name, MAX_TITLE_CHARS);
        let next_air_date = clean_opt_len(season_in.air_date, MAX_DATE_CHARS);
        let season_row = if let Some(existing_s) = season_by_num.remove(&season_in.season_number) {
            let changed = existing_s.name != next_name
                || existing_s.overview != season_in.overview
                || existing_s.poster_url != season_in.poster_url
                || existing_s.air_date != next_air_date;
            let current = if changed {
                let mut active: seasons::ActiveModel = existing_s.into();
                active.name = Set(next_name);
                active.overview = Set(season_in.overview);
                active.poster_url = Set(season_in.poster_url);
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
                overview: Set(season_in.overview),
                poster_url: Set(season_in.poster_url),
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
            let next_air_date = clean_opt_len(ep_in.air_date, MAX_DATE_CHARS);
            let ep_key = (season_in.season_number, ep_in.episode_number);
            if let Some(ep) = episode_by_key.remove(&ep_key) {
                let next_abs = ep_in.absolute_number.or(ep.absolute_number);
                let next_scene_s = ep_in.scene_season_number.or(ep.scene_season_number);
                let next_scene_e = ep_in.scene_episode_number.or(ep.scene_episode_number);
                let next_scene_abs = ep_in.scene_absolute_number.or(ep.scene_absolute_number);
                let next_air_ts = air_ts.or(ep.air_timestamp);

                let changed = ep.season_id != season_row.id
                    || ep.absolute_number != next_abs
                    || ep.scene_season_number != next_scene_s
                    || ep.scene_episode_number != next_scene_e
                    || ep.scene_absolute_number != next_scene_abs
                    || ep.title != next_title
                    || ep.overview != ep_in.overview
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
                    active.overview = Set(ep_in.overview);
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
                    overview: Set(ep_in.overview),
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
            let monitored = evaluate_monitor_preset(
                preset,
                ep.season_number,
                ep.episode_number,
                ep.air_date.as_deref(),
                ep.air_timestamp.map(|ts| ts.with_timezone(&Utc)),
                has_file,
                latest_season,
                now_utc,
            );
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
        recompute_target_rollups(
            tx,
            VersionTargetId::new(target.id),
            profile_opt,
            ruleset.as_deref(),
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
