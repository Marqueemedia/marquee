//! Single version-target metadata/profile/tag updates (`TargetService::update_target`).
//!
//! Owns transactional updates to `version_targets`, tag reconciliation, and rollup recomputation.
//! Does *not* own bulk updates (`targets::bulk`) or relocation (`targets::relocation`).
//! Invariant: acquires per-target lock (`target_locks.lock_target`) around updates to avoid races.


use std::sync::Arc;

use chrono::Utc;
use marquee_domain::{
    MediaItemId, QualityProfileId, RootFolderId,
    RoutingMode, RoutingRuleId, VersionTargetId,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set,
};

use marquee_db::PgLockExt;
use marquee_db::entities::{
    library_routing_rules, quality_profiles, root_folders, version_target_tags, version_targets,
};
use marquee_db::rollups::{
    load_domain_quality_profile_in_tx,
    recompute_target_rollups_with_options,
};

use crate::error::{CoreError, is_foreign_key_violation, is_unique_violation};
use crate::events::DomainEvent;
use crate::targets::{MAX_BATCH_INPUT, TargetService};
use crate::targets::types::{
    UpdateVersionTargetInput, VersionTargetDetail,
};
use crate::targets::validation::{
    clean_opt_len, dedup_tag_ids, ensure_folder_within_root, validate_folder_path,
    validate_label, validate_preferred_language, verify_and_lock_tags_exist_tx,
};


impl TargetService {
    pub async fn update_target(
        &self,
        id: VersionTargetId,
        input: UpdateVersionTargetInput,
    ) -> Result<VersionTargetDetail, CoreError> {
        let clean_label = input.label.as_deref().map(validate_label).transpose()?;
        let clean_path = input
            .folder_path
            .as_deref()
            .map(validate_folder_path)
            .transpose()?;
        let clean_tags = input.tag_ids.map(dedup_tag_ids);
        let validated_preferred_language = match input.preferred_language {
            Some(opt) => Some(validate_preferred_language(opt)?),
            None => None,
        };
        if clean_tags
            .as_ref()
            .is_some_and(|t| t.len() > MAX_BATCH_INPUT)
        {
            return Err(CoreError::validation(
                format!("tag_ids cannot exceed {MAX_BATCH_INPUT} items"),
                Some("tag_ids"),
            ));
        }

        let _target_lock = self.target_locks.lock_target(id).await;
        let ruleset = self.quality.compiled_ruleset().await?;
        let now_utc = Utc::now();
        let now = now_utc.fixed_offset();

        let (media_item_id, routing_fields_changed) = self
            .db
            .write_tx_retry(|tx| {
                let clean_label = clean_label.clone();
                let clean_path = clean_path.clone();
                let clean_tags = clean_tags.clone();
                let edition = input.edition.clone();
                let preferred_language = validated_preferred_language.clone();
                let ruleset = Arc::clone(&ruleset);
                Box::pin(async move {
                    // Canonical PG lock order:
                    // `root_folders -> tags -> quality_profiles -> library_routing_rules -> version_targets`.
                    if let Some(rfid) = input.root_folder_id
                        && root_folders::Entity::find_by_id(rfid.as_i64())
                            .lock_shared_pg(tx)
                            .one(tx)
                            .await?
                            .is_none()
                    {
                        return Err(CoreError::NotFound(format!(
                            "Root folder {} not found",
                            rfid.as_i64()
                        )));
                    }
                    if let Some(ref tids) = clean_tags {
                        verify_and_lock_tags_exist_tx(tx, tids).await?;
                    }
                    if let Some(Some(pid)) = input.quality_profile_id
                        && quality_profiles::Entity::find_by_id(pid.as_i64())
                            .lock_shared_pg(tx)
                            .one(tx)
                            .await?
                            .is_none()
                    {
                        return Err(CoreError::validation(
                            "Referenced root folder or quality profile does not exist",
                            Some("quality_profile_id"),
                        ));
                    }
                    if let Some(Some(rid)) = input.routed_by_rule_id
                        && library_routing_rules::Entity::find_by_id(rid.as_i64())
                            .lock_shared_pg(tx)
                            .one(tx)
                            .await?
                            .is_none()
                    {
                        return Err(CoreError::NotFound(format!(
                            "Routing rule {} not found",
                            rid.as_i64()
                        )));
                    }
                    let Some(existing) = version_targets::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Version target {} not found",
                            id.as_i64()
                        )));
                    };
                    let lib_id = existing.library_id;
                    let item_id = existing.media_item_id;
                    let prev_monitor_preset = existing.monitor_preset.clone();
                    let prev_quality_profile_id = existing.quality_profile_id;
                    let prev_edition = existing.edition.clone();
                    let eff_rf_id = input
                        .root_folder_id
                        .map(RootFolderId::as_i64)
                        .unwrap_or(existing.root_folder_id);
                    let Some(rf) = root_folders::Entity::find_by_id(eff_rf_id)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Root folder {eff_rf_id} not found"
                        )));
                    };
                    if rf.library_id != lib_id {
                        return Err(CoreError::validation(
                            "Root folder does not belong to target's library",
                            Some("root_folder_id"),
                        ));
                    }
                    let eff_folder_path = clean_path
                        .as_deref()
                        .unwrap_or(&existing.folder_path);
                    ensure_folder_within_root(eff_folder_path, &rf.path)?;

                    let rescore_files =
                        input.quality_profile_id.is_some() || preferred_language.is_some();
                    let effective_pid = match input.quality_profile_id {
                        Some(opt) => opt,
                        None => existing.quality_profile_id.map(QualityProfileId::new),
                    };
                    let profile = match effective_pid {
                        Some(pid) => {
                            let loaded = load_domain_quality_profile_in_tx(tx, pid).await?;
                            if input.quality_profile_id.is_some() && loaded.is_none() {
                                return Err(CoreError::validation(
                                    "Referenced root folder or quality profile does not exist",
                                    Some("quality_profile_id"),
                                ));
                            }
                            loaded
                        }
                        None => None,
                    };

                    let next_quality_profile_id = input
                        .quality_profile_id
                        .map(|opt| opt.map(QualityProfileId::as_i64))
                        .unwrap_or(prev_quality_profile_id);
                    let next_edition = match &edition {
                        Some(ed) => clean_opt_len(ed.clone(), 128),
                        None => prev_edition.clone(),
                    };
                    let mut tags_changed = false;

                    let mut active: version_targets::ActiveModel = existing.into();
                    if let Some(l) = clean_label {
                        active.label = Set(l);
                    }
                    if let Some(p) = clean_path {
                        active.folder_path = Set(p);
                    }
                    if let Some(rfid) = input.root_folder_id {
                        active.root_folder_id = Set(rfid.as_i64());
                    }
                    if let Some(opt_pid) = input.quality_profile_id {
                        active.quality_profile_id = Set(opt_pid.map(QualityProfileId::as_i64));
                    }
                    if let Some(mon) = input.monitored {
                        active.monitored = Set(mon);
                    }
                    if let Some(preset) = input.monitor_preset {
                        active.monitor_preset = Set(preset.as_str().to_string());
                    }
                    if let Some(mni) = input.monitor_new_items {
                        active.monitor_new_items = Set(mni.as_str().to_string());
                    }
                    if let Some(ed) = edition {
                        active.edition = Set(clean_opt_len(ed, 128));
                    }
                    if let Some(lang) = preferred_language {
                        active.preferred_language = Set(lang);
                    }
                    if let Some(avail) = input.minimum_availability {
                        active.minimum_availability = Set(avail.as_str().to_string());
                    }
                    if let Some(sf) = input.use_season_folders {
                        active.use_season_folders = Set(sf);
                    }
                    if let Some(rm) = input.routing_mode {
                        active.routing_mode = Set(rm.as_str().to_string());
                    }
                    if let Some(rb) = input.routed_by_rule_id {
                        active.routed_by_rule_id = Set(rb.map(RoutingRuleId::as_i64));
                    }
                    active.updated_at = Set(now);
                    active.update(tx).await.map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(
                                "A version target with this label already exists for this media item in this library"
                                    .to_string(),
                            )
                        } else if is_foreign_key_violation(&e) {
                            CoreError::validation(
                                "Referenced root folder or quality profile does not exist",
                                None::<&str>,
                            )
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    if let Some(tids) = clean_tags {
                        use sea_orm::{QuerySelect, sea_query::OnConflict};
                        let existing_tags: std::collections::BTreeSet<i64> =
                            version_target_tags::Entity::find()
                                .select_only()
                                .column(version_target_tags::Column::TagId)
                                .filter(
                                    version_target_tags::Column::VersionTargetId.eq(id.as_i64()),
                                )
                                .into_tuple::<i64>()
                                .all(tx)
                                .await?
                                .into_iter()
                                .collect();
                        let desired_tags: std::collections::BTreeSet<i64> =
                            tids.into_iter().map(|t| t.as_i64()).collect();
                        tags_changed = existing_tags != desired_tags;
                        let removed: Vec<i64> =
                            existing_tags.difference(&desired_tags).copied().collect();
                        for chunk in removed.chunks(400) {
                            version_target_tags::Entity::delete_many()
                                .filter(
                                    version_target_tags::Column::VersionTargetId.eq(id.as_i64()),
                                )
                                .filter(version_target_tags::Column::TagId.is_in(chunk.to_vec()))
                                .exec(tx)
                                .await?;
                        }
                        let added: Vec<version_target_tags::ActiveModel> = desired_tags
                            .difference(&existing_tags)
                            .copied()
                            .map(|tid| version_target_tags::ActiveModel {
                                version_target_id: Set(id.as_i64()),
                                tag_id: Set(tid),
                            })
                            .collect();
                        for chunk in added.chunks(400) {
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

                    if let Some(preset) = input.monitor_preset
                        && preset.as_str() != prev_monitor_preset
                    {
                        crate::targets::monitoring::apply_monitor_preset_to_episodes_in_tx(
                            tx,
                            id.as_i64(),
                            item_id,
                            preset,
                            now_utc,
                        )
                        .await?;
                    }

                    recompute_target_rollups_with_options(
                        tx,
                        id,
                        profile.as_ref(),
                        Some(ruleset.as_ref()),
                        rescore_files,
                    )
                    .await?;
                    let routing_fields_changed = tags_changed
                        || next_quality_profile_id != prev_quality_profile_id
                        || next_edition != prev_edition;
                    Ok::<_, CoreError>((MediaItemId::new(item_id), routing_fields_changed))
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id,
            reason: "target.updated".to_string(),
        });

        let mut detail = self.get_target_inner(id, !routing_fields_changed).await?;

        if routing_fields_changed && detail.summary.routing_mode == RoutingMode::Auto {
            detail.routing_suggestion = self
                .evaluate_retag_routing_suggestion(
                    id,
                    media_item_id,
                    &detail,
                    !input.suppress_auto_move,
                )
                .await?;
        }

        Ok(detail)
    }
}
