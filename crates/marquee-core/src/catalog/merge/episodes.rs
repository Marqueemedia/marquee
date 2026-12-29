//! Episode link, acquisition join-table, delayed-grab, and download-claim remapping for merges.
//!
//! Owns `reseed_target_episodes_for_dest_tx` and `remap_source_episode_references_tx`.
//! Does *not* own advisory locks, target label disambiguation, or `media_items` deletion
//! (`catalog::merge`).
//! Invariants: batches all `IN` / `insert_many` operations within SQLite's 999-parameter limit,
//! groups `activity_history` updates to avoid N+1 writes, and locks `pending_delayed_grabs`
//! in ascending PK order before cancelling orphaned holds.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, FixedOffset, Utc};
use marquee_db::PgLockExt;
use marquee_db::entities::{
    active_download_claims, activity_history, activity_history_episodes,
    download_blocklist_episodes, episodes, media_file_episodes, media_files,
    pending_delayed_grab_episodes, pending_delayed_grabs, tracked_download_episodes,
    tracked_downloads, version_target_episodes,
};
use marquee_domain::{MediaItemId, MonitorPreset};
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{
    ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set,
};

use super::MERGE_BATCH_CHUNK_SIZE;
use crate::catalog::evaluate_monitor_preset;
use crate::error::CoreError;

/// Clears stale `source_id` episode links on `target_id` and its files, then seeds
/// `version_target_episodes` for `dest_episodes`.
pub(super) async fn reseed_target_episodes_for_dest_tx(
    tx: &DatabaseTransaction,
    target_id: i64,
    target_monitored: bool,
    monitor_preset: MonitorPreset,
    dest_episodes: &[episodes::Model],
    latest_season: Option<i32>,
    now_utc: DateTime<Utc>,
) -> Result<(), CoreError> {
    version_target_episodes::Entity::delete_many()
        .filter(version_target_episodes::Column::VersionTargetId.eq(target_id))
        .exec(tx)
        .await?;

    let file_ids: Vec<i64> = media_files::Entity::find()
        .select_only()
        .column(media_files::Column::Id)
        .filter(media_files::Column::VersionTargetId.eq(target_id))
        .into_tuple()
        .all(tx)
        .await?;
    for chunk in file_ids.chunks(MERGE_BATCH_CHUNK_SIZE) {
        media_file_episodes::Entity::delete_many()
            .filter(media_file_episodes::Column::MediaFileId.is_in(chunk.to_vec()))
            .exec(tx)
            .await?;
    }

    if !dest_episodes.is_empty() {
        let vte_models: Vec<version_target_episodes::ActiveModel> = dest_episodes
            .iter()
            .map(|ep| {
                let ep_mon = target_monitored
                    && evaluate_monitor_preset(
                        monitor_preset,
                        ep.season_number,
                        ep.episode_number,
                        ep.air_date.as_deref(),
                        ep.air_timestamp.map(|ts| ts.with_timezone(&Utc)),
                        false,
                        latest_season,
                        now_utc,
                    );
                version_target_episodes::ActiveModel {
                    version_target_id: Set(target_id),
                    episode_id: Set(ep.id),
                    monitored: Set(ep_mon),
                    has_file: Set(false),
                    cutoff_met: Set(false),
                }
            })
            .collect();
        // 5 columns per row => 150 rows keeps SQLite bind params <= 750.
        for chunk in vte_models.chunks(150) {
            version_target_episodes::Entity::insert_many(chunk.to_vec())
                .exec(tx)
                .await?;
        }
    }
    Ok(())
}

/// Remaps `activity_history`, acquisition `*_episodes` join tables, and `active_download_claims`
/// from `source_id`'s episodes onto matching `(season_number, episode_number)` episodes of
/// `dest_id`, and cancels any pending delayed grabs left with zero episode links.
pub(super) async fn remap_source_episode_references_tx(
    tx: &DatabaseTransaction,
    source_id: MediaItemId,
    dest_id: MediaItemId,
    dest_episodes: &[episodes::Model],
    moved_tids: &[i64],
    now: DateTime<FixedOffset>,
) -> Result<(), CoreError> {
    let source_episodes = episodes::Entity::find()
        .filter(episodes::Column::MediaItemId.eq(source_id.as_i64()))
        .all(tx)
        .await?;
    let source_ep_ids: Vec<i64> = source_episodes.iter().map(|e| e.id).collect();
    if source_ep_ids.is_empty() {
        return Ok(());
    }

    let dest_ep_by_se: HashMap<(i32, i32), i64> = dest_episodes
        .iter()
        .map(|e| ((e.season_number, e.episode_number), e.id))
        .collect();
    let ep_remap: HashMap<i64, i64> = source_episodes
        .iter()
        .filter_map(|se| {
            dest_ep_by_se
                .get(&(se.season_number, se.episode_number))
                .map(|&de_id| (se.id, de_id))
        })
        .collect();

    // 1. Batch-remap activity_history.episode_id grouped by destination episode ID (unmapped -> NULL).
    let mut hist_ids_by_dest: HashMap<Option<i64>, Vec<i64>> = HashMap::new();
    for chunk in source_ep_ids.chunks(MERGE_BATCH_CHUNK_SIZE) {
        let hist_rows: Vec<(i64, Option<i64>)> = activity_history::Entity::find()
            .select_only()
            .column(activity_history::Column::Id)
            .column(activity_history::Column::EpisodeId)
            .filter(activity_history::Column::EpisodeId.is_in(chunk.to_vec()))
            .into_tuple()
            .all(tx)
            .await?;
        for (hid, eid_opt) in hist_rows {
            let mapped = eid_opt.and_then(|eid| ep_remap.get(&eid).copied());
            hist_ids_by_dest.entry(mapped).or_default().push(hid);
        }
    }
    for (mapped, hids) in hist_ids_by_dest {
        for chunk in hids.chunks(MERGE_BATCH_CHUNK_SIZE) {
            activity_history::Entity::update_many()
                .col_expr(activity_history::Column::EpisodeId, Expr::value(mapped))
                .filter(activity_history::Column::Id.is_in(chunk.to_vec()))
                .exec(tx)
                .await?;
        }
    }

    // 2. Remap activity_history_episodes, download_blocklist_episodes,
    //    tracked_download_episodes, and pending_delayed_grab_episodes.
    for chunk in source_ep_ids.chunks(MERGE_BATCH_CHUNK_SIZE) {
        let c = chunk.to_vec();
        let ahe = activity_history_episodes::Entity::find()
            .filter(activity_history_episodes::Column::EpisodeId.is_in(c.clone()))
            .all(tx)
            .await?;
        if !ahe.is_empty() {
            let new_rows: Vec<activity_history_episodes::ActiveModel> = ahe
                .iter()
                .filter_map(|r| {
                    ep_remap
                        .get(&r.episode_id)
                        .map(|&de| activity_history_episodes::ActiveModel {
                            activity_history_id: Set(r.activity_history_id),
                            episode_id: Set(de),
                        })
                })
                .collect();
            for ins_chunk in new_rows.chunks(MERGE_BATCH_CHUNK_SIZE) {
                match activity_history_episodes::Entity::insert_many(ins_chunk.to_vec())
                    .on_conflict(
                        OnConflict::columns([
                            activity_history_episodes::Column::ActivityHistoryId,
                            activity_history_episodes::Column::EpisodeId,
                        ])
                        .do_nothing()
                        .to_owned(),
                    )
                    .exec(tx)
                    .await
                {
                    Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            activity_history_episodes::Entity::delete_many()
                .filter(activity_history_episodes::Column::EpisodeId.is_in(c.clone()))
                .exec(tx)
                .await?;
        }

        let dbe = download_blocklist_episodes::Entity::find()
            .filter(download_blocklist_episodes::Column::EpisodeId.is_in(c.clone()))
            .all(tx)
            .await?;
        if !dbe.is_empty() {
            let new_rows: Vec<download_blocklist_episodes::ActiveModel> = dbe
                .iter()
                .filter_map(|r| {
                    ep_remap
                        .get(&r.episode_id)
                        .map(|&de| download_blocklist_episodes::ActiveModel {
                            blocklist_id: Set(r.blocklist_id),
                            episode_id: Set(de),
                        })
                })
                .collect();
            for ins_chunk in new_rows.chunks(MERGE_BATCH_CHUNK_SIZE) {
                match download_blocklist_episodes::Entity::insert_many(ins_chunk.to_vec())
                    .on_conflict(
                        OnConflict::columns([
                            download_blocklist_episodes::Column::BlocklistId,
                            download_blocklist_episodes::Column::EpisodeId,
                        ])
                        .do_nothing()
                        .to_owned(),
                    )
                    .exec(tx)
                    .await
                {
                    Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            download_blocklist_episodes::Entity::delete_many()
                .filter(download_blocklist_episodes::Column::EpisodeId.is_in(c.clone()))
                .exec(tx)
                .await?;
        }

        let tde = tracked_download_episodes::Entity::find()
            .filter(tracked_download_episodes::Column::EpisodeId.is_in(c.clone()))
            .all(tx)
            .await?;
        if !tde.is_empty() {
            let new_rows: Vec<tracked_download_episodes::ActiveModel> = tde
                .iter()
                .filter_map(|r| {
                    ep_remap
                        .get(&r.episode_id)
                        .map(|&de| tracked_download_episodes::ActiveModel {
                            tracked_download_id: Set(r.tracked_download_id),
                            episode_id: Set(de),
                        })
                })
                .collect();
            for ins_chunk in new_rows.chunks(MERGE_BATCH_CHUNK_SIZE) {
                match tracked_download_episodes::Entity::insert_many(ins_chunk.to_vec())
                    .on_conflict(
                        OnConflict::columns([
                            tracked_download_episodes::Column::TrackedDownloadId,
                            tracked_download_episodes::Column::EpisodeId,
                        ])
                        .do_nothing()
                        .to_owned(),
                    )
                    .exec(tx)
                    .await
                {
                    Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            tracked_download_episodes::Entity::delete_many()
                .filter(tracked_download_episodes::Column::EpisodeId.is_in(c.clone()))
                .exec(tx)
                .await?;
        }

        let pge = pending_delayed_grab_episodes::Entity::find()
            .filter(pending_delayed_grab_episodes::Column::EpisodeId.is_in(c.clone()))
            .all(tx)
            .await?;
        if !pge.is_empty() {
            let new_rows: Vec<pending_delayed_grab_episodes::ActiveModel> = pge
                .iter()
                .filter_map(|r| {
                    ep_remap
                        .get(&r.episode_id)
                        .map(|&de| pending_delayed_grab_episodes::ActiveModel {
                            pending_grab_id: Set(r.pending_grab_id),
                            episode_id: Set(de),
                        })
                })
                .collect();
            for ins_chunk in new_rows.chunks(MERGE_BATCH_CHUNK_SIZE) {
                match pending_delayed_grab_episodes::Entity::insert_many(ins_chunk.to_vec())
                    .on_conflict(
                        OnConflict::columns([
                            pending_delayed_grab_episodes::Column::PendingGrabId,
                            pending_delayed_grab_episodes::Column::EpisodeId,
                        ])
                        .do_nothing()
                        .to_owned(),
                    )
                    .exec(tx)
                    .await
                {
                    Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            pending_delayed_grab_episodes::Entity::delete_many()
                .filter(pending_delayed_grab_episodes::Column::EpisodeId.is_in(c))
                .exec(tx)
                .await?;
        }
    }

    // 3. Lock pending delayed grabs in ascending PK order and cancel any left with zero episode
    //    links so empty-episode wildcard holds never block the merged series.
    let pending_ids: Vec<i64> = pending_delayed_grabs::Entity::find()
        .select_only()
        .column(pending_delayed_grabs::Column::Id)
        .filter(pending_delayed_grabs::Column::MediaItemId.eq(dest_id.as_i64()))
        .filter(pending_delayed_grabs::Column::State.eq("pending"))
        .order_by_asc(pending_delayed_grabs::Column::Id)
        .lock_exclusive_pg(tx)
        .into_tuple::<i64>()
        .all(tx)
        .await?;
    if !pending_ids.is_empty() {
        let mut has_eps: HashSet<i64> = HashSet::new();
        for chunk in pending_ids.chunks(MERGE_BATCH_CHUNK_SIZE) {
            let pids: Vec<i64> = pending_delayed_grab_episodes::Entity::find()
                .select_only()
                .column(pending_delayed_grab_episodes::Column::PendingGrabId)
                .filter(pending_delayed_grab_episodes::Column::PendingGrabId.is_in(chunk.to_vec()))
                .into_tuple()
                .all(tx)
                .await?;
            has_eps.extend(pids);
        }
        let orphaned_ids: Vec<i64> = pending_ids
            .into_iter()
            .filter(|id| !has_eps.contains(id))
            .collect();
        for chunk in orphaned_ids.chunks(MERGE_BATCH_CHUNK_SIZE) {
            pending_delayed_grabs::Entity::update_many()
                .col_expr(pending_delayed_grabs::Column::State, Expr::value("cancelled"))
                .col_expr(
                    pending_delayed_grabs::Column::Reason,
                    Expr::value("Cancelled during catalog merge: source episodes unmapped"),
                )
                .col_expr(pending_delayed_grabs::Column::UpdatedAt, Expr::value(now))
                .filter(pending_delayed_grabs::Column::Id.is_in(chunk.to_vec()))
                .exec(tx)
                .await?;
        }
    }

    // 4. Remap active_download_claims keys ("target:{tid}:ep:{old_eid}") for moved targets.
    if !moved_tids.is_empty() {
        let mut td_ids: Vec<i64> = Vec::new();
        for chunk in moved_tids.chunks(MERGE_BATCH_CHUNK_SIZE) {
            let rows: Vec<i64> = tracked_downloads::Entity::find()
                .select_only()
                .column(tracked_downloads::Column::Id)
                .filter(tracked_downloads::Column::VersionTargetId.is_in(chunk.to_vec()))
                .into_tuple()
                .all(tx)
                .await?;
            td_ids.extend(rows);
        }
        let source_ep_set: HashSet<i64> = source_ep_ids.into_iter().collect();
        for chunk in td_ids.chunks(MERGE_BATCH_CHUNK_SIZE) {
            let claims = active_download_claims::Entity::find()
                .filter(active_download_claims::Column::TrackedDownloadId.is_in(chunk.to_vec()))
                .all(tx)
                .await?;
            for claim in claims {
                if let Some((prefix, eid_str)) = claim.claim_key.rsplit_once(":ep:")
                    && let Ok(old_eid) = eid_str.parse::<i64>()
                    && source_ep_set.contains(&old_eid)
                {
                    let mapped = ep_remap.get(&old_eid).copied();
                    let old_key = claim.claim_key.clone();
                    let td_id = claim.tracked_download_id;
                    let created_at = claim.created_at;
                    active_download_claims::Entity::delete_by_id(old_key)
                        .exec(tx)
                        .await?;
                    if let Some(new_eid) = mapped {
                        let new_key = format!("{prefix}:ep:{new_eid}");
                        match active_download_claims::Entity::insert(
                            active_download_claims::ActiveModel {
                                claim_key: Set(new_key),
                                tracked_download_id: Set(td_id),
                                created_at: Set(created_at),
                            },
                        )
                        .on_conflict(
                            OnConflict::column(active_download_claims::Column::ClaimKey)
                                .do_nothing()
                                .to_owned(),
                        )
                        .exec(tx)
                        .await
                        {
                            Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
                            Err(e) => return Err(e.into()),
                        }
                    }
                }
            }
        }
    }

    Ok(())
}
