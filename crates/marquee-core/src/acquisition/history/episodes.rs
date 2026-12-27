//! Episode join-table helpers for `activity_history`, `download_blocklist`, and active grabs.
//!
//! Owns chunked idempotent `write_tx` inserts and batched `ReadDb` loaders for
//! `activity_history_episodes`, `download_blocklist_episodes`, and
//! `AcquisitionService::active_grabbed_episodes_for_targets`.
//! Does *not* own history/blocklist CRUD (`history::mod`, `history::blocklist`).
//! Invariant: uses `OnConflict::do_nothing()` so re-recording existing joins never fails; chunks
//! `IN (...)` and `insert_many` batches within SQLite's 999 bind parameter cap.

use std::collections::{BTreeSet, HashMap, HashSet};

use marquee_db::entities::{
    activity_history_episodes, download_blocklist_episodes, media_file_episodes,
    tracked_download_episodes, tracked_downloads,
};
use marquee_domain::{DownloadState, EpisodeId, VersionTargetId};
use sea_orm::sea_query::OnConflict;
use sea_orm::{
    ColumnTrait, DatabaseConnection, DatabaseTransaction, EntityTrait, QueryFilter, QuerySelect,
    Set,
};

use crate::acquisition::AcquisitionService;
use crate::acquisition::validation::SQL_IN_CHUNK_SIZE;
use crate::error::CoreError;

const JOIN_INSERT_CHUNK_SIZE: usize = 400;

fn dedup_positive_ids(ids: &[i64]) -> Vec<i64> {
    ids.iter()
        .copied()
        .filter(|&id| id > 0)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

pub(crate) async fn record_activity_history_episodes_tx(
    tx: &DatabaseTransaction,
    history_id: i64,
    episode_ids: &[i64],
) -> Result<(), sea_orm::DbErr> {
    let unique = dedup_positive_ids(episode_ids);
    if unique.is_empty() {
        return Ok(());
    }
    let models: Vec<activity_history_episodes::ActiveModel> = unique
        .into_iter()
        .map(|eid| activity_history_episodes::ActiveModel {
            activity_history_id: Set(history_id),
            episode_id: Set(eid),
        })
        .collect();
    for chunk in models.chunks(JOIN_INSERT_CHUNK_SIZE) {
        match activity_history_episodes::Entity::insert_many(chunk.to_vec())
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
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub(crate) async fn record_blocklist_episodes_tx(
    tx: &DatabaseTransaction,
    blocklist_id: i64,
    episode_ids: &[i64],
) -> Result<(), sea_orm::DbErr> {
    let unique = dedup_positive_ids(episode_ids);
    if unique.is_empty() {
        return Ok(());
    }
    let models: Vec<download_blocklist_episodes::ActiveModel> = unique
        .into_iter()
        .map(|eid| download_blocklist_episodes::ActiveModel {
            blocklist_id: Set(blocklist_id),
            episode_id: Set(eid),
        })
        .collect();
    for chunk in models.chunks(JOIN_INSERT_CHUNK_SIZE) {
        match download_blocklist_episodes::Entity::insert_many(chunk.to_vec())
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
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub(crate) async fn load_tracked_download_episode_ids_tx(
    tx: &DatabaseTransaction,
    tracked_download_id: i64,
) -> Result<Vec<i64>, sea_orm::DbErr> {
    let mut ids: Vec<i64> = tracked_download_episodes::Entity::find()
        .select_only()
        .column(tracked_download_episodes::Column::EpisodeId)
        .filter(tracked_download_episodes::Column::TrackedDownloadId.eq(tracked_download_id))
        .into_tuple()
        .all(tx)
        .await?;
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

pub(crate) async fn load_media_file_episode_ids_tx(
    tx: &DatabaseTransaction,
    media_file_id: i64,
) -> Result<Vec<i64>, sea_orm::DbErr> {
    let mut ids: Vec<i64> = media_file_episodes::Entity::find()
        .select_only()
        .column(media_file_episodes::Column::EpisodeId)
        .filter(media_file_episodes::Column::MediaFileId.eq(media_file_id))
        .into_tuple()
        .all(tx)
        .await?;
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

pub(crate) async fn load_activity_history_episodes_map(
    conn: &DatabaseConnection,
    history_ids: &[i64],
) -> Result<HashMap<i64, Vec<EpisodeId>>, sea_orm::DbErr> {
    let unique = dedup_positive_ids(history_ids);
    let mut out: HashMap<i64, Vec<EpisodeId>> = HashMap::new();
    for chunk in unique.chunks(SQL_IN_CHUNK_SIZE) {
        let rows: Vec<(i64, i64)> = activity_history_episodes::Entity::find()
            .select_only()
            .column(activity_history_episodes::Column::ActivityHistoryId)
            .column(activity_history_episodes::Column::EpisodeId)
            .filter(
                activity_history_episodes::Column::ActivityHistoryId.is_in(chunk.iter().copied()),
            )
            .into_tuple()
            .all(conn)
            .await?;
        for (hid, eid) in rows {
            out.entry(hid).or_default().push(EpisodeId::new(eid));
        }
    }
    for eps in out.values_mut() {
        eps.sort_by_key(|e| e.as_i64());
        eps.dedup();
    }
    Ok(out)
}

pub(crate) async fn load_activity_history_episode_ids_tx(
    tx: &DatabaseTransaction,
    history_id: i64,
) -> Result<Vec<i64>, sea_orm::DbErr> {
    let mut ids: Vec<i64> = activity_history_episodes::Entity::find()
        .select_only()
        .column(activity_history_episodes::Column::EpisodeId)
        .filter(activity_history_episodes::Column::ActivityHistoryId.eq(history_id))
        .into_tuple()
        .all(tx)
        .await?;
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

pub(crate) async fn load_blocklist_episodes_map(
    conn: &DatabaseConnection,
    blocklist_ids: &[i64],
) -> Result<HashMap<i64, Vec<EpisodeId>>, sea_orm::DbErr> {
    let unique = dedup_positive_ids(blocklist_ids);
    let mut out: HashMap<i64, Vec<EpisodeId>> = HashMap::new();
    for chunk in unique.chunks(SQL_IN_CHUNK_SIZE) {
        let rows: Vec<(i64, i64)> = download_blocklist_episodes::Entity::find()
            .select_only()
            .column(download_blocklist_episodes::Column::BlocklistId)
            .column(download_blocklist_episodes::Column::EpisodeId)
            .filter(
                download_blocklist_episodes::Column::BlocklistId.is_in(chunk.iter().copied()),
            )
            .into_tuple()
            .all(conn)
            .await?;
        for (bid, eid) in rows {
            out.entry(bid).or_default().push(EpisodeId::new(eid));
        }
    }
    for eps in out.values_mut() {
        eps.sort_by_key(|e| e.as_i64());
        eps.dedup();
    }
    Ok(out)
}

impl AcquisitionService {
    /// Returns `(version_target_id, episode_id)` pairs with an active (non-terminal, non-seeding)
    /// tracked download for the given targets. Strictly read-only (`ReadDb`).
    pub async fn active_grabbed_episodes_for_targets(
        &self,
        target_ids: &[VersionTargetId],
    ) -> Result<HashSet<(i64, i64)>, CoreError> {
        let unique: Vec<i64> = target_ids
            .iter()
            .map(|t| t.as_i64())
            .filter(|&id| id > 0)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if unique.is_empty() {
            return Ok(HashSet::new());
        }
        let inactive = [
            DownloadState::ImportedSeeding.as_str(),
            DownloadState::Imported.as_str(),
            DownloadState::Failed.as_str(),
            DownloadState::Removed.as_str(),
        ];
        let conn = self.db.read().conn();
        let mut target_by_td: HashMap<i64, i64> = HashMap::new();
        for chunk in unique.chunks(SQL_IN_CHUNK_SIZE) {
            let rows: Vec<(i64, Option<i64>)> = tracked_downloads::Entity::find()
                .select_only()
                .column(tracked_downloads::Column::Id)
                .column(tracked_downloads::Column::VersionTargetId)
                .filter(tracked_downloads::Column::VersionTargetId.is_in(chunk.iter().copied()))
                .filter(tracked_downloads::Column::State.is_not_in(inactive))
                .into_tuple()
                .all(conn)
                .await?;
            for (td_id, tid_opt) in rows {
                if let Some(tid) = tid_opt {
                    target_by_td.insert(td_id, tid);
                }
            }
        }
        if target_by_td.is_empty() {
            return Ok(HashSet::new());
        }
        let td_ids: Vec<i64> = target_by_td.keys().copied().collect();
        let mut out = HashSet::new();
        for chunk in td_ids.chunks(SQL_IN_CHUNK_SIZE) {
            let rows: Vec<(i64, i64)> = tracked_download_episodes::Entity::find()
                .select_only()
                .column(tracked_download_episodes::Column::TrackedDownloadId)
                .column(tracked_download_episodes::Column::EpisodeId)
                .filter(
                    tracked_download_episodes::Column::TrackedDownloadId
                        .is_in(chunk.iter().copied()),
                )
                .into_tuple()
                .all(conn)
                .await?;
            for (td_id, eid) in rows {
                if let Some(&tid) = target_by_td.get(&td_id) {
                    out.insert((tid, eid));
                }
            }
        }
        Ok(out)
    }
}
