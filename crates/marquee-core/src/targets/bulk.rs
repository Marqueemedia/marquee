//! Bulk target mutation operations (`bulk_update_targets`).
//!
//! Owns applying quality profile, monitoring (including episodic presets, new-item monitoring,
//! and season folders), movie minimum availability, root folder, and tag add/remove edits
//! across multiple `version_targets` in one transaction. Does *not* own single-target CRUD
//! (`targets::crud`) or physical file relocation (`targets::relocation`).
//! Invariants: acquires target locks in deterministic sorted order, scopes movie-only and
//! episodic-only fields by `media_items.media_type`, batches N×M tag mutations, and deduplicates
//! post-commit `DomainEvent::MediaUpdated` emissions per media item.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use chrono::Utc;
use marquee_db::entities::{media_items, root_folders, version_target_tags, version_targets};
use marquee_db::rollups::{
    RollupPolicy, load_domain_quality_profile_in_tx, recompute_target_rollups_with_policy,
};
use marquee_domain::quality::QualityProfile;
use marquee_domain::{MediaItemId, MonitorPreset, QualityProfileId, VersionTargetId};
use sea_orm::sea_query::OnConflict;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set,
};

use crate::error::CoreError;
use crate::events::DomainEvent;

use super::types::{BulkUpdateTargetsInput, VersionTargetSummary};
use super::validation::{
    dedup_tag_ids, ensure_folder_within_root, load_targets_tags_map, model_to_target_summary,
    validate_label, verify_tags_exist,
};
use super::{CUTOFF_RECOMPUTE_CHUNK_SIZE, MAX_BATCH_INPUT, TargetService};

const SQL_IN_CHUNK_SIZE: usize = 500;
const BULK_ROLLUP_CHUNK_SIZE: usize = 20;

impl TargetService {
    /// Applies monitoring, quality profile, root folder, and tag updates across multiple
    /// `version_targets` atomically under sorted per-target locks.
    ///
    /// Side effects: recomputes quality cutoffs for changed profiles and publishes deduplicated
    /// `DomainEvent::MediaUpdated` events per affected media item after commit.
    pub async fn bulk_update_targets(
        &self,
        input: BulkUpdateTargetsInput,
    ) -> Result<Vec<VersionTargetSummary>, CoreError> {
        let target_ids: Vec<i64> = input
            .target_ids
            .into_iter()
            .map(VersionTargetId::as_i64)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if target_ids.is_empty() {
            return Ok(Vec::new());
        }
        if target_ids.len() > MAX_BATCH_INPUT {
            return Err(CoreError::validation(
                format!("target_ids cannot exceed {MAX_BATCH_INPUT} items"),
                Some("target_ids"),
            ));
        }

        let add_tags = dedup_tag_ids(input.add_tag_ids);
        let remove_tags = dedup_tag_ids(input.remove_tag_ids);
        if add_tags.len() > MAX_BATCH_INPUT {
            return Err(CoreError::validation(
                format!("add_tag_ids cannot exceed {MAX_BATCH_INPUT} items"),
                Some("add_tag_ids"),
            ));
        }
        if remove_tags.len() > MAX_BATCH_INPUT {
            return Err(CoreError::validation(
                format!("remove_tag_ids cannot exceed {MAX_BATCH_INPUT} items"),
                Some("remove_tag_ids"),
            ));
        }

        let clean_label = input.label.as_deref().map(validate_label).transpose()?;
        let ruleset = self.quality.compiled_ruleset().await?;
        let _target_locks = self
            .target_locks
            .lock_targets(target_ids.iter().copied().map(VersionTargetId::new))
            .await;

        let now_utc = Utc::now();
        let now = now_utc.fixed_offset();
        let rescore_files = input.quality_profile_id.is_some();

        // Phase 1: commit target metadata and tag updates in a single fast write_tx_retry
        // (without holding the SQLite writer lock across 500 rollup recomputations).
        let updated_targets_with_profiles: Vec<(i64, Option<i64>)> = self
            .db
            .write_tx_retry(|tx| {
                let target_ids = target_ids.clone();
                let add_tags = add_tags.clone();
                let remove_tags = remove_tags.clone();
                let clean_label = clean_label.clone();
                Box::pin(async move {
                    verify_tags_exist(tx, &add_tags).await?;

                    let rf_row = if let Some(rfid) = input.root_folder_id {
                        let Some(rf) = root_folders::Entity::find_by_id(rfid.as_i64())
                            .one(tx)
                            .await?
                        else {
                            return Err(CoreError::NotFound(format!(
                                "Root folder {} not found",
                                rfid.as_i64()
                            )));
                        };
                        Some(rf)
                    } else {
                        None
                    };

                    if let Some(Some(new_pid)) = input.quality_profile_id {
                        let exists = load_domain_quality_profile_in_tx(tx, new_pid)
                            .await?
                            .is_some();
                        if !exists {
                            return Err(CoreError::validation(
                                "Referenced quality profile does not exist",
                                Some("quality_profile_id"),
                            ));
                        }
                    }

                    let mut targets = Vec::with_capacity(target_ids.len());
                    for chunk in target_ids.chunks(SQL_IN_CHUNK_SIZE) {
                        let mut batch = version_targets::Entity::find()
                            .filter(version_targets::Column::Id.is_in(chunk.to_vec()))
                            .order_by_asc(version_targets::Column::Id)
                            .all(tx)
                            .await?;
                        targets.append(&mut batch);
                    }
                    targets.sort_by_key(|t| t.id);
                    if targets.len() != target_ids.len() {
                        return Err(CoreError::NotFound(
                            "One or more version targets do not exist".to_string(),
                        ));
                    }
                    if let Some(ref rf) = rf_row {
                        for t in &targets {
                            if t.library_id != rf.library_id {
                                return Err(CoreError::validation(
                                    "Bulk root_folder_id does not belong to every selected target's library",
                                    Some("root_folder_id"),
                                ));
                            }
                            ensure_folder_within_root(&t.folder_path, &rf.path)?;
                        }
                    }
                    let media_ids: Vec<i64> = targets
                        .iter()
                        .map(|t| t.media_item_id)
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect();
                    let needs_media_types = input.minimum_availability.is_some()
                        || input.monitor_preset.is_some()
                        || input.monitor_new_items.is_some()
                        || input.use_season_folders.is_some();
                    let mut media_types_by_item: HashMap<i64, String> = HashMap::new();
                    if needs_media_types {
                        for media_chunk in media_ids.chunks(SQL_IN_CHUNK_SIZE) {
                            let rows: Vec<(i64, String)> = media_items::Entity::find()
                                .select_only()
                                .column(media_items::Column::Id)
                                .column(media_items::Column::MediaType)
                                .filter(media_items::Column::Id.is_in(media_chunk.to_vec()))
                                .into_tuple()
                                .all(tx)
                                .await?;
                            for (mid, mt) in rows {
                                media_types_by_item.insert(mid, mt);
                            }
                        }
                    }

                    if let Some(ref new_label) = clean_label {
                        // Guard against duplicate (library_id, media_item_id, label) within the
                        // selected batch AND against unselected sibling targets in the same library.
                        let mut batch_keys: HashSet<(i64, i64)> =
                            HashSet::with_capacity(targets.len());
                        for t in &targets {
                            if !batch_keys.insert((t.library_id, t.media_item_id)) {
                                return Err(CoreError::Conflict(format!(
                                    "Cannot assign version label '{new_label}' to multiple selected versions of the same title in the same library"
                                )));
                            }
                        }
                        let selected_set: HashSet<i64> = target_ids.iter().copied().collect();
                        for media_chunk in media_ids.chunks(SQL_IN_CHUNK_SIZE) {
                            let existing_same_label = version_targets::Entity::find()
                                .filter(
                                    version_targets::Column::MediaItemId.is_in(media_chunk.to_vec()),
                                )
                                .filter(version_targets::Column::Label.eq(new_label))
                                .all(tx)
                                .await?;
                            for sibling in existing_same_label {
                                if !selected_set.contains(&sibling.id)
                                    && batch_keys
                                        .contains(&(sibling.library_id, sibling.media_item_id))
                                {
                                    return Err(CoreError::Conflict(format!(
                                        "A version target with label '{new_label}' already exists for one of the selected titles in its library"
                                    )));
                                }
                            }
                        }
                    }

                    let mut pairs = Vec::with_capacity(targets.len());
                    for t in targets {
                        let tid = t.id;
                        let item_id = t.media_item_id;
                        let was_monitored = t.monitored;
                        let is_movie = media_types_by_item
                            .get(&item_id)
                            .map(String::as_str)
                            == Some("movie");
                        let effective_pid = match input.quality_profile_id {
                            Some(opt) => opt.map(QualityProfileId::as_i64),
                            None => t.quality_profile_id,
                        };
                        let mut active: version_targets::ActiveModel = t.into();
                        if let Some(ref new_label) = clean_label {
                            active.label = Set(new_label.clone());
                        }
                        if let Some(m) = input.monitored {
                            active.monitored = Set(m);
                        }
                        if let Some(opt_pid) = input.quality_profile_id {
                            active.quality_profile_id = Set(opt_pid.map(QualityProfileId::as_i64));
                        }
                        if let Some(rfid) = input.root_folder_id {
                            active.root_folder_id = Set(rfid.as_i64());
                        }
                        if is_movie {
                            if let Some(avail) = input.minimum_availability {
                                active.minimum_availability = Set(avail.as_str().to_string());
                            }
                        } else {
                            if let Some(preset) = input.monitor_preset {
                                active.monitor_preset = Set(preset.as_str().to_string());
                                if input.monitored.is_none()
                                    && preset != MonitorPreset::None
                                    && !was_monitored
                                {
                                    active.monitored = Set(true);
                                }
                            }
                            if let Some(mni) = input.monitor_new_items {
                                active.monitor_new_items = Set(mni.as_str().to_string());
                            }
                            if let Some(sf) = input.use_season_folders {
                                active.use_season_folders = Set(sf);
                            }
                        }
                        active.updated_at = Set(now);
                        active.update(tx).await.map_err(|e| {
                            if crate::error::is_unique_violation(&e) {
                                CoreError::Conflict(
                                    "A version target with that label already exists in this library"
                                        .to_string(),
                                )
                            } else {
                                e.into()
                            }
                        })?;
                        if !is_movie
                            && let Some(preset) = input.monitor_preset
                        {
                            crate::targets::monitoring::apply_monitor_preset_to_episodes_in_tx(
                                tx, tid, item_id, preset, now_utc,
                            )
                            .await?;
                        }
                        pairs.push((tid, effective_pid));
                    }

                    // Batch tag removals across all selected targets (400+400 <= 800 bind params).
                    if !remove_tags.is_empty() {
                        let rm_raw: Vec<i64> = remove_tags.iter().map(|tg| tg.as_i64()).collect();
                        for tid_chunk in target_ids.chunks(400) {
                            for rm_chunk in rm_raw.chunks(400) {
                                version_target_tags::Entity::delete_many()
                                    .filter(
                                        version_target_tags::Column::VersionTargetId
                                            .is_in(tid_chunk.to_vec()),
                                    )
                                    .filter(
                                        version_target_tags::Column::TagId.is_in(rm_chunk.to_vec()),
                                    )
                                    .exec(tx)
                                    .await?;
                            }
                        }
                    }

                    // Batch tag additions across all selected targets instead of N×M single INSERTs.
                    if !add_tags.is_empty() {
                        let mut tag_models =
                            Vec::with_capacity(target_ids.len().saturating_mul(add_tags.len()));
                        for &tid in &target_ids {
                            for tag_id in &add_tags {
                                tag_models.push(version_target_tags::ActiveModel {
                                    version_target_id: Set(tid),
                                    tag_id: Set(tag_id.as_i64()),
                                });
                            }
                        }
                        // 2 columns per row => 400 rows keeps SQLite bind params <= 800.
                        for chunk in tag_models.chunks(400) {
                            match version_target_tags::Entity::insert_many(chunk.to_vec())
                                .on_conflict(
                                    OnConflict::columns([
                                        version_target_tags::Column::VersionTargetId,
                                        version_target_tags::Column::TagId,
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
                    }

                    Ok::<_, CoreError>(pairs)
                })
            })
            .await?;

        // Phase 2: recompute target rollups in small chunked write_tx_retry batches so other writers
        // can interleave cleanly on SQLite.
        for chunk in updated_targets_with_profiles.chunks(BULK_ROLLUP_CHUNK_SIZE) {
            let chunk_vec = chunk.to_vec();
            let ruleset = Arc::clone(&ruleset);
            self.db
                .write_tx_retry(|tx| {
                    let chunk_vec = chunk_vec.clone();
                    let ruleset = Arc::clone(&ruleset);
                    Box::pin(async move {
                        let policy = RollupPolicy::load_from_tx(tx).await?;
                        let mut profiles_by_id: HashMap<i64, Option<QualityProfile>> =
                            HashMap::new();
                        for (tid, effective_pid) in chunk_vec {
                            let profile_opt = if let Some(pid) = effective_pid {
                                if let Some(cached) = profiles_by_id.get(&pid) {
                                    cached.as_ref()
                                } else {
                                    let loaded = load_domain_quality_profile_in_tx(
                                        tx,
                                        QualityProfileId::new(pid),
                                    )
                                    .await?;
                                    profiles_by_id.insert(pid, loaded);
                                    profiles_by_id.get(&pid).and_then(|o| o.as_ref())
                                }
                            } else {
                                None
                            };
                            recompute_target_rollups_with_policy(
                                tx,
                                VersionTargetId::new(tid),
                                profile_opt,
                                Some(ruleset.as_ref()),
                                rescore_files,
                                Some(&policy),
                            )
                            .await?;
                        }
                        Ok::<(), CoreError>(())
                    })
                })
                .await?;
        }

        let updated_ids: Vec<i64> = updated_targets_with_profiles
            .into_iter()
            .map(|(tid, _)| tid)
            .collect();
        let read_conn = self.db.read().conn();
        let mut rows = Vec::with_capacity(updated_ids.len());
        for chunk in updated_ids.chunks(SQL_IN_CHUNK_SIZE) {
            let mut batch = version_targets::Entity::find()
                .filter(version_targets::Column::Id.is_in(chunk.to_vec()))
                .order_by_asc(version_targets::Column::Id)
                .all(read_conn)
                .await?;
            rows.append(&mut batch);
        }
        rows.sort_by_key(|r| r.id);
        let mut tags_map = load_targets_tags_map(read_conn, &rows).await?;
        let unique_media_ids: BTreeSet<i64> = rows.iter().map(|r| r.media_item_id).collect();
        for media_id in unique_media_ids {
            self.events.publish(DomainEvent::MediaUpdated {
                media_item_id: MediaItemId::new(media_id),
                reason: "target.bulk_updated".to_string(),
            });
        }
        Ok(rows
            .into_iter()
            .map(|r| {
                let tags = tags_map.remove(&r.id).unwrap_or_default();
                model_to_target_summary(r, tags)
            })
            .collect())
    }

    pub async fn recompute_cutoffs_for_profile(
        &self,
        profile_id: QualityProfileId,
    ) -> Result<usize, CoreError> {
        let ruleset = self.quality.compiled_ruleset().await?;
        let target_ids: Vec<i64> = version_targets::Entity::find()
            .select_only()
            .column(version_targets::Column::Id)
            .filter(version_targets::Column::QualityProfileId.eq(profile_id.as_i64()))
            .order_by_asc(version_targets::Column::Id)
            .into_tuple()
            .all(self.db.read().conn())
            .await?;

        let mut updated = 0usize;
        for chunk in target_ids.chunks(CUTOFF_RECOMPUTE_CHUNK_SIZE) {
            let chunk_vec = chunk.to_vec();
            let ruleset = Arc::clone(&ruleset);
            let chunk_updated = self
                .db
                .write_tx_retry(|tx| {
                    let chunk_vec = chunk_vec.clone();
                    let ruleset = Arc::clone(&ruleset);
                    Box::pin(async move {
                        let Some(profile) =
                            load_domain_quality_profile_in_tx(tx, profile_id).await?
                        else {
                            return Ok::<_, CoreError>(0);
                        };
                        let policy = RollupPolicy::load_from_tx(tx).await?;
                        let targets = version_targets::Entity::find()
                            .filter(version_targets::Column::Id.is_in(chunk_vec))
                            .filter(
                                version_targets::Column::QualityProfileId.eq(profile_id.as_i64()),
                            )
                            .order_by_asc(version_targets::Column::Id)
                            .all(tx)
                            .await?;
                        let mut count = 0usize;
                        for t in targets {
                            recompute_target_rollups_with_policy(
                                tx,
                                VersionTargetId::new(t.id),
                                Some(&profile),
                                Some(ruleset.as_ref()),
                                true,
                                Some(&policy),
                            )
                            .await?;
                            count += 1;
                        }
                        Ok::<_, CoreError>(count)
                    })
                })
                .await?;
            updated += chunk_updated;
        }

        Ok(updated)
    }

    /// Recompute rollups in chunks for targets detached from a deleted quality profile.
    /// Re-checks `quality_profile_id IS NULL` inside each transaction so targets reassigned
    /// before the background job runs are never clobbered.
    pub async fn recompute_cutoffs_for_detached_targets(
        &self,
        target_ids: &[i64],
    ) -> Result<usize, CoreError> {
        let mut sorted_ids: Vec<i64> = target_ids.to_vec();
        sorted_ids.sort_unstable();
        sorted_ids.dedup();
        let mut updated = 0usize;
        for chunk in sorted_ids.chunks(CUTOFF_RECOMPUTE_CHUNK_SIZE) {
            let chunk_vec = chunk.to_vec();
            let chunk_updated = self
                .db
                .write_tx_retry(|tx| {
                    let chunk_vec = chunk_vec.clone();
                    Box::pin(async move {
                        let still_detached: Vec<i64> = version_targets::Entity::find()
                            .select_only()
                            .column(version_targets::Column::Id)
                            .filter(version_targets::Column::Id.is_in(chunk_vec))
                            .filter(version_targets::Column::QualityProfileId.is_null())
                            .order_by_asc(version_targets::Column::Id)
                            .into_tuple()
                            .all(tx)
                            .await?;
                        if !still_detached.is_empty() {
                            marquee_db::entities::media_files::Entity::update_many()
                                .col_expr(
                                    marquee_db::entities::media_files::Column::CustomFormatScore,
                                    sea_orm::sea_query::Expr::value(Option::<i32>::None),
                                )
                                .filter(
                                    marquee_db::entities::media_files::Column::VersionTargetId
                                        .is_in(still_detached.clone()),
                                )
                                .exec(tx)
                                .await?;
                        }
                        let mut count = 0usize;
                        for tid in still_detached {
                            marquee_db::rollups::recompute_target_rollups(
                                tx,
                                VersionTargetId::new(tid),
                                None,
                                None,
                            )
                            .await?;
                            count += 1;
                        }
                        Ok::<_, CoreError>(count)
                    })
                })
                .await?;
            updated += chunk_updated;
        }
        Ok(updated)
    }
}
