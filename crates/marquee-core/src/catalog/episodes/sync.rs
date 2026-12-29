//! Transactional season and episode reconciliation (`sync_seasons_and_episodes*`).
//!
//! Owns `SeriesEpisodesLock`, `CatalogService::sync_seasons_and_episodes`, and
//! `sync_seasons_and_episodes_unlocked_tx`, including structural/air-date change tracking and
//! safe ghost-episode pruning.
//! Does *not* own anime XEM/AniList correlation (`episodes::anime_correlation`) or file links.
//! Invariant: enforces `catalog:media:{id}` + season artwork lock proofs via `SeriesEpisodesLock`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::marker::PhantomData;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use marquee_db::entities::{
    episodes, media_file_episodes, media_files, media_items, seasons,
    version_target_episodes, version_targets,
};
use marquee_db::rollups::{
    load_domain_quality_profile_in_tx,
    recompute_target_rollups_with_options,
};
use marquee_domain::quality::{CompiledRuleset, QualityProfile};
use marquee_domain::{
    MediaItemId, MediaType, MonitorPreset,
    QualityProfileId, VersionTargetId,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait,
    QueryFilter, QuerySelect, Set,
};

use crate::catalog::{CATALOG_BATCH_CHUNK_SIZE, CatalogService};
use crate::catalog::types::{
    EpisodeSyncSummary, UpsertEpisodeInput,
    UpsertSeasonInput, evaluate_monitor_preset,
};
use crate::catalog::validation::{
    MAX_DATE_CHARS, MAX_IMAGE_URL_CHARS, MAX_TITLE_CHARS, clean_opt_len, clean_opt_text,
};
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::quality::{QualityService, load_compiled_ruleset_from_db};


impl CatalogService {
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
        let (summary, deferred_season_artwork) = self
            .db
            .write_tx_retry(|tx| {
                let seasons_in = seasons_in.clone();
                let preloaded_ruleset = preloaded_ruleset.clone();
                Box::pin(async move {
                    let existing_season_ids: Vec<i64> = seasons::Entity::find()
                        .select_only()
                        .column(seasons::Column::Id)
                        .filter(seasons::Column::MediaItemId.eq(media_item_id.as_i64()))
                        .into_tuple::<i64>()
                        .all(tx)
                        .await?;
                    let mut advisory_keys = Vec::with_capacity(1 + existing_season_ids.len());
                    advisory_keys.push(format!("catalog:media:{}", media_item_id.as_i64()));
                    for &sid in &existing_season_ids {
                        advisory_keys.push(crate::artwork::season_artwork_lock_key(sid));
                    }
                    let advisory_refs: Vec<&str> =
                        advisory_keys.iter().map(String::as_str).collect();
                    marquee_db::acquire_tx_advisory_locks(tx, &advisory_refs).await?;
                    let ep_lock = SeriesEpisodesLock::from_acquired_keys(
                        tx,
                        media_item_id,
                        existing_season_ids.into_iter().collect(),
                        &advisory_keys,
                    );
                    sync_seasons_and_episodes_unlocked_tx(
                        tx,
                        &ep_lock,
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

        sync_deferred_season_artwork(&self.db, deferred_season_artwork, now_utc.fixed_offset())
            .await?;

        self.notify_artwork_pending();
        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id,
            reason: "catalog.episodes_synced".to_string(),
        });

        Ok(summary)
    }

}

/// Syncs deferred season artwork rows (for seasons concurrently inserted before this TX acquired
/// `catalog:media:{id}`) in a dedicated `write_tx_retry` with one upfront sorted advisory lock batch.
pub(in crate::catalog) async fn sync_deferred_season_artwork(
    db: &marquee_db::DbPools,
    deferred: Vec<(i64, Option<String>)>,
    now: chrono::DateTime<chrono::FixedOffset>,
) -> Result<(), CoreError> {
    if deferred.is_empty() {
        return Ok(());
    }
    db.write_tx_retry(|tx| {
        let deferred = deferred.clone();
        Box::pin(async move {
            let lock_keys: Vec<String> = deferred
                .iter()
                .map(|(sid, _)| crate::artwork::season_artwork_lock_key(*sid))
                .collect();
            let lock_refs: Vec<&str> = lock_keys.iter().map(String::as_str).collect();
            marquee_db::acquire_tx_advisory_locks(tx, &lock_refs).await?;
            for (sid, poster_url) in deferred {
                let lock = crate::artwork::SeasonArtworkLock::from_acquired_keys(
                    tx, sid, &lock_keys,
                );
                let _ = crate::artwork::sync_season_artwork_unlocked_tx(
                    tx,
                    &lock,
                    poster_url.as_deref(),
                    now,
                )
                .await?;
            }
            Ok::<(), CoreError>(())
        })
    })
    .await
}

/// Compile-time + debug-verified witness that `catalog:media:{media_item_id}` and
/// `media_artwork:season:{sid}` (for every `sid` in `prelocked_season_ids`) are held in `tx`.
pub(in crate::catalog) struct SeriesEpisodesLock<'tx> {
    media_item_id: MediaItemId,
    prelocked_season_ids: HashSet<i64>,
    _tx: PhantomData<&'tx DatabaseTransaction>,
}

impl<'tx> SeriesEpisodesLock<'tx> {
    pub(in crate::catalog) fn from_acquired_keys<S: AsRef<str>>(
        _tx: &'tx DatabaseTransaction,
        media_item_id: MediaItemId,
        prelocked_season_ids: HashSet<i64>,
        acquired_keys: &[S],
    ) -> Self {
        let expected_media = format!("catalog:media:{}", media_item_id.as_i64());
        debug_assert!(
            acquired_keys.iter().any(|k| k.as_ref() == expected_media),
            "SeriesEpisodesLock missing `{expected_media}` in upfront lock batch"
        );
        for &sid in &prelocked_season_ids {
            let expected_season = crate::artwork::season_artwork_lock_key(sid);
            debug_assert!(
                acquired_keys.iter().any(|k| k.as_ref() == expected_season),
                "SeriesEpisodesLock missing `{expected_season}` in upfront lock batch"
            );
        }
        Self {
            media_item_id,
            prelocked_season_ids,
            _tx: PhantomData,
        }
    }

    pub(in crate::catalog) fn media_item_id(&self) -> MediaItemId {
        self.media_item_id
    }

    fn season_artwork_lock(
        &self,
        tx: &'tx DatabaseTransaction,
        season_id: i64,
    ) -> Option<crate::artwork::SeasonArtworkLock<'tx>> {
        self.prelocked_season_ids.contains(&season_id).then(|| {
            crate::artwork::SeasonArtworkLock::from_prelocked_season_ids(
                tx,
                season_id,
                &self.prelocked_season_ids,
            )
        })
    }
}

/// Caller must prove `catalog:media:{media_item_id}` and pre-locked season artwork advisory locks
/// via [`SeriesEpisodesLock`]. Any pre-existing season concurrently inserted before lock
/// acquisition is returned in the second tuple element for [`sync_deferred_season_artwork`].
pub(in crate::catalog) async fn sync_seasons_and_episodes_unlocked_tx<'tx>(
    tx: &'tx DatabaseTransaction,
    lock: &SeriesEpisodesLock<'tx>,
    seasons_in: Vec<UpsertSeasonInput>,
    preloaded_ruleset: Option<Arc<CompiledRuleset>>,
    now_utc: DateTime<Utc>,
    prune_missing: bool,
    rescore_files: bool,
) -> Result<(EpisodeSyncSummary, Vec<(i64, Option<String>)>), CoreError> {
    let media_item_id = lock.media_item_id();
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
    let mut any_structural_or_air_change = false;
    let mut new_episodes: Vec<episodes::ActiveModel> = Vec::new();
    let mut incoming_season_nums: BTreeSet<i32> = BTreeSet::new();
    let mut incoming_ep_keys: BTreeSet<(i32, i32)> = BTreeSet::new();
    let mut deferred_season_artwork: Vec<(i64, Option<String>)> = Vec::new();

    for season_in in deduped_seasons.into_values() {
        incoming_season_nums.insert(season_in.season_number);
        let next_name = clean_opt_len(season_in.name, MAX_TITLE_CHARS);
        let next_overview = clean_opt_text(season_in.overview);
        let next_poster = clean_opt_len(season_in.poster_url, MAX_IMAGE_URL_CHARS);
        let next_air_date = clean_opt_len(season_in.air_date, MAX_DATE_CHARS);
        let (season_row, is_new_season) =
            if let Some(existing_s) = season_by_num.remove(&season_in.season_number) {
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
                (current, false)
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
                (inserted, true)
            };
        let season_art_lock = if is_new_season {
            Some(crate::artwork::SeasonArtworkLock::for_uncommitted_insert(
                tx,
                season_row.id,
            ))
        } else {
            lock.season_artwork_lock(tx, season_row.id)
        };
        if let Some(art_lock) = season_art_lock {
            let _ = crate::artwork::sync_season_artwork_unlocked_tx(
                tx,
                &art_lock,
                season_row.poster_url.as_deref(),
                now_utc.fixed_offset(),
            )
            .await?;
        } else {
            deferred_season_artwork.push((season_row.id, season_row.poster_url.clone()));
        }
        seasons_upserted += 1;

        for ep_in in season_in.episodes {
            let air_ts = ep_in.air_timestamp.map(|ts| ts.fixed_offset());
            let next_title = clean_opt_len(ep_in.title, MAX_TITLE_CHARS);
            let next_ep_overview = clean_opt_text(ep_in.overview);
            let next_air_date = clean_opt_len(ep_in.air_date, MAX_DATE_CHARS);
            let ep_key = (season_in.season_number, ep_in.episode_number);
            incoming_ep_keys.insert(ep_key);
            if let Some(ep) = episode_by_key.remove(&ep_key) {
                let next_tvdb_id = ep_in.tvdb_id.or(ep.tvdb_id);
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
                    || ep.tvdb_id != next_tvdb_id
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
                    if ep.season_id != season_row.id
                        || ep.air_date != next_air_date
                        || ep.air_timestamp != next_air_ts
                    {
                        any_structural_or_air_change = true;
                    }
                    let mut active: episodes::ActiveModel = ep.into();
                    active.season_id = Set(season_row.id);
                    active.tvdb_id = Set(next_tvdb_id);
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
                any_structural_or_air_change = true;
                new_episodes.push(episodes::ActiveModel {
                    media_item_id: Set(media_item_id.as_i64()),
                    season_id: Set(season_row.id),
                    season_number: Set(season_in.season_number),
                    episode_number: Set(ep_in.episode_number),
                    tvdb_id: Set(ep_in.tvdb_id),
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
        // 14 columns per row => 60 rows keeps SQLite bind params <= 840 (< 999 limit).
        for chunk in new_episodes.chunks(60) {
            episodes::Entity::insert_many(chunk.to_vec())
                .exec(tx)
                .await?;
        }
    }

    // Opt-in ghost episode & empty season pruning on error-free full season syncs:
    // never delete episodes linked to media files, tracked downloads, or pending delayed grabs.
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

                let dl_rows: Vec<i64> = marquee_db::entities::tracked_download_episodes::Entity::find()
                    .select_only()
                    .column(marquee_db::entities::tracked_download_episodes::Column::EpisodeId)
                    .filter(
                        marquee_db::entities::tracked_download_episodes::Column::EpisodeId
                            .is_in(chunk.to_vec()),
                    )
                    .into_tuple()
                    .all(tx)
                    .await?;
                linked_ep_ids.extend(dl_rows);

                let dg_rows: Vec<i64> =
                    marquee_db::entities::pending_delayed_grab_episodes::Entity::find()
                        .select_only()
                        .column(
                            marquee_db::entities::pending_delayed_grab_episodes::Column::EpisodeId,
                        )
                        .filter(
                            marquee_db::entities::pending_delayed_grab_episodes::Column::EpisodeId
                                .is_in(chunk.to_vec()),
                        )
                        .into_tuple()
                        .all(tx)
                        .await?;
                linked_ep_ids.extend(dg_rows);
            }
            let deletable_ep_ids: Vec<i64> = stale_ep_ids
                .into_iter()
                .filter(|eid| !linked_ep_ids.contains(eid))
                .collect();
            if !deletable_ep_ids.is_empty() {
                any_structural_or_air_change = true;
            }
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

    use sea_orm::QueryOrder;
    let targets = version_targets::Entity::find()
        .filter(version_targets::Column::MediaItemId.eq(media_item_id.as_i64()))
        .order_by_asc(version_targets::Column::Id)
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
            let monitored = if monitor_new_items_none || (is_subsequent_sync && !target.monitored) {
                false
            } else if is_subsequent_sync
                && matches!(
                    preset,
                    MonitorPreset::FirstSeason
                        | MonitorPreset::Pilot
                        | MonitorPreset::Existing
                        | MonitorPreset::None
                )
            {
                // When `monitor_new_items == "all"` on a monitored, already-seeded series,
                // newly synced non-special episodes should be monitored even if the initial
                // preset only covered season 1, the pilot, existing files, or none.
                ep.season_number > 0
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
        let had_new_vtes = !new_vtes.is_empty();
        if had_new_vtes {
            target_episodes_added += new_vtes.len();
            // 5 columns per row => 150 rows keeps SQLite bind params <= 750.
            for chunk in new_vtes.chunks(150) {
                version_target_episodes::Entity::insert_many(chunk.to_vec())
                    .exec(tx)
                    .await?;
            }
        }
        if !had_new_vtes && !any_structural_or_air_change && !rescore_files {
            continue;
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

    Ok((
        EpisodeSyncSummary {
            media_item_id,
            seasons_upserted,
            episodes_upserted,
            target_episodes_added,
            targets_recomputed,
        },
        deferred_season_artwork,
    ))
}

