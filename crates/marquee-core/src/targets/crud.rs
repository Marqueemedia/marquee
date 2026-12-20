use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::quality::QualityProfile;
use marquee_domain::{
    CollisionLevel, GenreId, LibraryId, MediaItemId, MediaType, QualityProfileId, QueueClass,
    RootFolderId, RoutingMode, RoutingRuleId, RoutingStage, SourceKind, VersionTargetId,
};
use sea_orm::sea_query::{Expr, ExprTrait, OnConflict, Query};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, Set,
};
use serde_json::json;

use marquee_db::entities::{
    episodes, libraries, library_default_tags, media_files, media_item_genres, media_items,
    root_folders, version_target_episodes, version_target_tags, version_targets,
};
use marquee_db::rollups::{
    load_domain_quality_profile_in_tx, recompute_target_rollups,
    recompute_target_rollups_with_options,
};
use marquee_db::{PageRequest, Paginated};

use crate::catalog::evaluate_monitor_preset;
use crate::error::{CoreError, is_foreign_key_violation, is_unique_violation};
use crate::events::DomainEvent;
use crate::jobs::{EnqueueJobRequest, target_move_dedup_key};
use crate::media_fs::{
    OUTBOX_TOPIC_MEDIA_SERVER_REFRESH, OUTBOX_TOPIC_NOTIFICATION_DISPATCH,
    create_dir_all_with_perms, ensure_within_root, hash_dedup_key, load_media_management_config,
    move_to_recycle_bin, prune_empty_dirs_up_to, resolve_target_base_dir, resolve_target_dir,
};
use crate::outbox::{MEDIA_SERVER_REFRESH_DEBOUNCE_SECS, OutboxDispatcher, OutboxEventInput};
use crate::routing::{EvaluateRoutingInput, RoutingSuggestion};
use super::{CUTOFF_RECOMPUTE_CHUNK_SIZE, JOB_TARGET_MOVE, MAX_BATCH_INPUT, TargetService};

const SQL_IN_CHUNK_SIZE: usize = 500;
const BULK_ROLLUP_CHUNK_SIZE: usize = 20;
use super::exclusions::record_import_exclusion_in_tx;
use super::types::{
    BulkUpdateTargetsInput, CreateVersionTargetInput, MoveCollisionAction, MoveTargetRequest,
    TargetListFilter, UpdateVersionTargetInput, VersionTargetDetail, VersionTargetSummary,
};
use super::validation::{
    clean_opt_len, dedup_tag_ids, ensure_folder_within_root, load_target_episodes,
    load_target_files, load_target_tags, load_targets_tags_map, model_to_target_summary,
    validate_folder_path, validate_label, validate_preferred_language, verify_tags_exist,
};

impl TargetService {

    pub async fn create_target(
        &self,
        input: CreateVersionTargetInput,
    ) -> Result<VersionTargetDetail, CoreError> {
        self.create_target_with_routing(input, RoutingMode::Auto, None)
            .await
    }

    pub async fn create_target_with_routing(
        &self,
        input: CreateVersionTargetInput,
        routing_mode: RoutingMode,
        routed_by_rule_id: Option<RoutingRuleId>,
    ) -> Result<VersionTargetDetail, CoreError> {
        let label = validate_label(&input.label)?;
        let folder_path = validate_folder_path(&input.folder_path)?;
        let edition = clean_opt_len(input.edition, 128);
        let preferred_language = validate_preferred_language(input.preferred_language)?;
        let explicit_tags = dedup_tag_ids(input.tag_ids);
        if explicit_tags.len() > MAX_BATCH_INPUT {
            return Err(CoreError::validation(
                format!("tag_ids cannot exceed {MAX_BATCH_INPUT} items"),
                Some("tag_ids"),
            ));
        }
        let ruleset = self.quality.compiled_ruleset().await?;
        let now_utc = Utc::now();
        let now = now_utc.fixed_offset();

        let (target_id, root_path) = self
            .db
            .write_tx(|tx| {
                let label = label.clone();
                let folder_path = folder_path.clone();
                let edition = edition.clone();
                let preferred_language = preferred_language.clone();
                let explicit_tags = explicit_tags.clone();
                let ruleset = Arc::clone(&ruleset);
                Box::pin(async move {
                    let Some(item) = media_items::Entity::find_by_id(input.media_item_id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Media item {} not found",
                            input.media_item_id.as_i64()
                        )));
                    };
                    let Some(lib) = libraries::Entity::find_by_id(input.library_id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Library {} not found",
                            input.library_id.as_i64()
                        )));
                    };
                    if lib.media_type != item.media_type {
                        return Err(CoreError::validation(
                            format!(
                                "Library '{}' expects '{}' media, cannot attach '{}' item",
                                lib.name, lib.media_type, item.media_type
                            ),
                            Some("library_id"),
                        ));
                    }
                    let Some(rf) = root_folders::Entity::find_by_id(input.root_folder_id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Root folder {} not found",
                            input.root_folder_id.as_i64()
                        )));
                    };
                    if rf.library_id != lib.id {
                        return Err(CoreError::validation(
                            "Root folder does not belong to the specified library",
                            Some("root_folder_id"),
                        ));
                    }
                    ensure_folder_within_root(&folder_path, &rf.path)?;

                    // Pre-check duplicate (library_id, media_item_id, label) so conflicts map
                    // cleanly to 409 Conflict before hitting `uq_vt_library_media_label`.
                    let duplicate_label = version_targets::Entity::find()
                        .filter(version_targets::Column::LibraryId.eq(lib.id))
                        .filter(version_targets::Column::MediaItemId.eq(item.id))
                        .filter(version_targets::Column::Label.eq(&label))
                        .one(tx)
                        .await?
                        .is_some();
                    if duplicate_label {
                        return Err(CoreError::Conflict(format!(
                            "A version target with label '{label}' already exists for this media item in library '{}'",
                            lib.name
                        )));
                    }

                    let resolved_profile_id = if let Some(pid) = input.quality_profile_id {
                        Some(pid)
                    } else if input.inherit_library_defaults
                        && input.source_kind == SourceKind::Scan
                    {
                        match lib.scan_quality_profile_mode.as_str() {
                            "library_default" => {
                                lib.default_quality_profile_id.map(QualityProfileId::new)
                            }
                            "explicit" => lib
                                .scan_quality_profile_id
                                .or(lib.default_quality_profile_id)
                                .map(QualityProfileId::new),
                            _ => None, // "none": keep existing files without assigning a profile
                        }
                    } else {
                        None
                    };

                    let profile = match resolved_profile_id {
                        Some(pid) => load_domain_quality_profile_in_tx(tx, pid).await?,
                        None => None,
                    };
                    if resolved_profile_id.is_some() && profile.is_none() {
                        return Err(CoreError::validation(
                            "Referenced library, root folder, or quality profile does not exist",
                            Some("quality_profile_id"),
                        ));
                    }

                    verify_tags_exist(tx, &explicit_tags).await?;
                    let mut all_tag_ids: BTreeSet<i64> =
                        explicit_tags.iter().map(|t| t.as_i64()).collect();
                    if input.inherit_library_defaults {
                        let lib_tags = library_default_tags::Entity::find()
                            .filter(library_default_tags::Column::LibraryId.eq(lib.id))
                            .all(tx)
                            .await?;
                        for lt in lib_tags {
                            all_tag_ids.insert(lt.tag_id);
                        }
                    }

                    let inserted = version_targets::ActiveModel {
                        media_item_id: Set(item.id),
                        library_id: Set(lib.id),
                        root_folder_id: Set(rf.id),
                        label: Set(label),
                        folder_path: Set(folder_path),
                        quality_profile_id: Set(resolved_profile_id
                            .map(QualityProfileId::as_i64)),
                        monitored: Set(input.monitored),
                        monitor_preset: Set(input.monitor_preset.as_str().to_string()),
                        edition: Set(edition),
                        preferred_language: Set(preferred_language),
                        minimum_availability: Set(input
                            .minimum_availability
                            .as_str()
                            .to_string()),
                        use_season_folders: Set(input.use_season_folders),
                        source_kind: Set(input.source_kind.as_str().to_string()),
                        file_count: Set(0),
                        total_size_bytes: Set(0),
                        monitored_episode_count: Set(0),
                        available_episode_count: Set(0),
                        missing_monitored_count: Set(0),
                        best_resolution: Set(None),
                        best_hdr: Set(None),
                        cutoff_met: Set(false),
                        routing_mode: Set(routing_mode.as_str().to_string()),
                        routed_by_rule_id: Set(routed_by_rule_id.map(RoutingRuleId::as_i64)),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(
                                "A version target with this label already exists for this media item in this library"
                                    .to_string(),
                            )
                        } else if is_foreign_key_violation(&e) {
                            CoreError::validation(
                                "Referenced library, root folder, or quality profile does not exist",
                                None::<&str>,
                            )
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    let tag_models: Vec<version_target_tags::ActiveModel> = all_tag_ids
                        .into_iter()
                        .map(|tid| version_target_tags::ActiveModel {
                            version_target_id: Set(inserted.id),
                            tag_id: Set(tid),
                        })
                        .collect();
                    for chunk in tag_models.chunks(MAX_BATCH_INPUT) {
                        version_target_tags::Entity::insert_many(chunk.to_vec())
                            .exec(tx)
                            .await?;
                    }

                    if item.media_type != "movie" {
                        seed_target_episodes_in_tx(
                            tx,
                            inserted.id,
                            item.id,
                            input.monitor_preset,
                            now_utc,
                        )
                        .await?;
                    }

                    recompute_target_rollups(
                        tx,
                        VersionTargetId::new(inserted.id),
                        profile.as_ref(),
                        Some(ruleset.as_ref()),
                    )
                    .await?;

                    Ok::<_, CoreError>((VersionTargetId::new(inserted.id), PathBuf::from(rf.path)))
                })
            })
            .await?;

        if input.source_kind != SourceKind::Scan {
            self.maybe_precreate_empty_folder(&root_path, &folder_path)
                .await;
        }

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: input.media_item_id,
            reason: "target.created".to_string(),
        });

        self.get_target(target_id).await
    }

    async fn maybe_precreate_empty_folder(&self, root_path: &Path, folder_path: &str) {
        let Ok(mm_cfg) = load_media_management_config(&self.config_store).await else {
            return;
        };
        if !mm_cfg.create_empty_folders || mm_cfg.read_only_mode {
            return;
        }
        let root_owned = root_path.to_path_buf();
        let folder_owned = folder_path.to_string();
        let dir_mode = mm_cfg.set_permissions.then(|| mm_cfg.chmod_folder.clone());
        let create_res = tokio::task::spawn_blocking(move || {
            let resolved_dir = resolve_target_dir(&root_owned, &folder_owned)?;
            create_dir_all_with_perms(&resolved_dir, dir_mode.as_deref())
        })
        .await;
        match create_res {
            Ok(Err(err)) => {
                tracing::warn!(
                    folder = %folder_path,
                    error = %err,
                    "Failed to pre-create empty media folder"
                );
            }
            Err(err) => {
                tracing::warn!(
                    folder = %folder_path,
                    error = %err,
                    "Task panicked while pre-creating empty media folder"
                );
            }
            Ok(Ok(())) => {}
        }
    }

    pub async fn get_target(&self, id: VersionTargetId) -> Result<VersionTargetDetail, CoreError> {
        let conn = self.db.read().conn();
        let Some(row) = version_targets::Entity::find_by_id(id.as_i64())
            .one(conn)
            .await?
        else {
            return Err(CoreError::NotFound(format!(
                "Version target {} not found",
                id.as_i64()
            )));
        };
        let tag_ids = load_target_tags(conn, row.id).await?;
        let summary = model_to_target_summary(row, tag_ids);
        let files = load_target_files(conn, id.as_i64()).await?;
        let ep_rows = load_target_episodes(conn, id.as_i64()).await?;
        let mut detail = VersionTargetDetail {
            summary,
            files,
            episodes: ep_rows,
            routing_suggestion: None,
        };
        if detail.summary.routing_mode == RoutingMode::Auto {
            detail.routing_suggestion = self
                .evaluate_routing_suggestion_readonly(
                    id,
                    detail.summary.media_item_id,
                    &detail,
                    RoutingStage::Reconcile,
                )
                .await?
                .map(|(suggestion, _)| suggestion);
        }
        Ok(detail)
    }

    pub async fn list_targets(
        &self,
        filter: TargetListFilter,
        page: PageRequest,
    ) -> Result<Paginated<VersionTargetSummary>, CoreError> {
        let conn = self.db.read().conn();
        let norm = page.normalized();
        let mut cond = Condition::all();

        if let Some(lid) = filter.library_id {
            cond = cond.add(version_targets::Column::LibraryId.eq(lid.as_i64()));
        }
        if let Some(mid) = filter.media_item_id {
            cond = cond.add(version_targets::Column::MediaItemId.eq(mid.as_i64()));
        }
        if let Some(mon) = filter.monitored {
            cond = cond.add(version_targets::Column::Monitored.eq(mon));
        }
        if filter.wanted_missing {
            cond = cond.add(version_targets::Column::Monitored.eq(true));
            cond = cond.add(version_targets::Column::MissingMonitoredCount.gt(0));
        }
        if filter.wanted_cutoff {
            cond = cond.add(version_targets::Column::Monitored.eq(true));
            cond = cond.add(version_targets::Column::FileCount.gt(0));
            cond = cond.add(version_targets::Column::CutoffMet.eq(false));
        }
        if let Some(qpid) = filter.quality_profile_id {
            cond = cond.add(version_targets::Column::QualityProfileId.eq(qpid.as_i64()));
        }
        if let Some(tid) = filter.tag_id {
            let sub = Query::select()
                .column(version_target_tags::Column::VersionTargetId)
                .from(version_target_tags::Entity)
                .and_where(Expr::col(version_target_tags::Column::TagId).eq(tid.as_i64()))
                .to_owned();
            cond = cond.add(version_targets::Column::Id.in_subquery(sub));
        }

        let total = version_targets::Entity::find()
            .filter(cond.clone())
            .count(conn)
            .await?;
        let rows = version_targets::Entity::find()
            .filter(cond)
            .order_by_asc(version_targets::Column::Id)
            .offset(norm.offset)
            .limit(norm.page_size)
            .all(conn)
            .await?;

        let mut tags_map = load_targets_tags_map(conn, &rows).await?;
        let items = rows
            .into_iter()
            .map(|r| {
                let tags = tags_map.remove(&r.id).unwrap_or_default();
                model_to_target_summary(r, tags)
            })
            .collect();
        Ok(Paginated::new(items, norm, total))
    }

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

        let ruleset = self.quality.compiled_ruleset().await?;
        let now_utc = Utc::now();
        let now = now_utc.fixed_offset();

        let media_item_id = self
            .db
            .write_tx(|tx| {
                let clean_label = clean_label.clone();
                let clean_path = clean_path.clone();
                let clean_tags = clean_tags.clone();
                let edition = input.edition.clone();
                let preferred_language = validated_preferred_language.clone();
                let ruleset = Arc::clone(&ruleset);
                Box::pin(async move {
                    let Some(existing) = version_targets::Entity::find_by_id(id.as_i64())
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

                    if let Some(ref tids) = clean_tags {
                        verify_tags_exist(tx, tids).await?;
                    }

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
                        version_target_tags::Entity::delete_many()
                            .filter(version_target_tags::Column::VersionTargetId.eq(id.as_i64()))
                            .exec(tx)
                            .await?;
                        if !tids.is_empty() {
                            let tag_models: Vec<version_target_tags::ActiveModel> = tids
                                .into_iter()
                                .map(|tid| version_target_tags::ActiveModel {
                                    version_target_id: Set(id.as_i64()),
                                    tag_id: Set(tid.as_i64()),
                                })
                                .collect();
                            version_target_tags::Entity::insert_many(tag_models)
                                .exec(tx)
                                .await?;
                        }
                    }

                    if let Some(preset) = input.monitor_preset
                        && preset.as_str() != prev_monitor_preset
                    {
                        super::monitoring::apply_monitor_preset_to_episodes_in_tx(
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
                    Ok::<_, CoreError>(MediaItemId::new(item_id))
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id,
            reason: "target.updated".to_string(),
        });

        let mut detail = self.get_target(id).await?;

        let routing_trigger = clean_tags.is_some()
            || input.quality_profile_id.is_some()
            || input.edition.is_some();
        if routing_trigger && detail.summary.routing_mode == RoutingMode::Auto {
            detail.routing_suggestion = self
                .evaluate_retag_routing_suggestion(id, media_item_id, &detail)
                .await?;
        }

        Ok(detail)
    }

    /// Pure read-only routing suggestion check safe for both `GET` (`RoutingStage::Reconcile`)
    /// and retag updates (`RoutingStage::Retag`). Never performs DB writes.
    async fn evaluate_routing_suggestion_readonly(
        &self,
        id: VersionTargetId,
        media_item_id: MediaItemId,
        detail: &VersionTargetDetail,
        stage: RoutingStage,
    ) -> Result<Option<(RoutingSuggestion, bool)>, CoreError> {
        let Some(ref routing) = self.routing else {
            return Ok(None);
        };
        let conn = self.db.read().conn();
        let Ok(Some(item)) = media_items::Entity::find_by_id(media_item_id.as_i64())
            .one(conn)
            .await
        else {
            return Ok(None);
        };

        let media_type = item
            .media_type
            .parse::<MediaType>()
            .unwrap_or(MediaType::Movie);
        let genre_ids: Vec<GenreId> = media_item_genres::Entity::find()
            .filter(media_item_genres::Column::MediaItemId.eq(item.id))
            .all(conn)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|g| GenreId::new(g.genre_id))
            .collect();

        let Ok(eval_out) = routing
            .evaluate_for_context(EvaluateRoutingInput {
                stage,
                media_type,
                media_item_id: Some(media_item_id),
                moving_target_id: Some(id),
                tag_ids: detail.summary.tag_ids.clone(),
                genre_ids,
                quality_profile_id: detail.summary.quality_profile_id,
                has_file: detail.summary.file_count > 0,
                file_resolution: detail.summary.best_resolution.clone(),
                file_hdr_format: detail.summary.best_hdr.clone(),
                content_rating: item.content_rating.clone(),
                original_language: item.original_language.clone(),
                edition: detail.summary.edition.clone(),
                proposed_folder_path: Some(detail.summary.folder_path.clone()),
                proposed_label: Some(detail.summary.label.clone()),
            })
            .await
        else {
            return Ok(None);
        };

        let (Some(rule_id), Some(rule_name), Some(dest_lib_id), Some(dest_rf_id)) = (
            eval_out.evaluation.matched_rule_id,
            eval_out.evaluation.matched_rule_name.clone(),
            eval_out.evaluation.target_library_id,
            eval_out.evaluation.target_root_folder_id,
        ) else {
            return Ok(None);
        };
        if dest_lib_id == detail.summary.library_id && dest_rf_id == detail.summary.root_folder_id {
            return Ok(None);
        }

        let collision_level = eval_out
            .collision
            .as_ref()
            .map(|c| c.level)
            .unwrap_or(CollisionLevel::None);
        let suggested_label = eval_out
            .collision
            .as_ref()
            .and_then(|c| c.suggested_label.clone())
            .or_else(|| eval_out.resolved_label.clone());
        let suggested_folder_path = eval_out
            .collision
            .as_ref()
            .and_then(|c| c.suggested_folder_path.clone());

        Ok(Some((
            RoutingSuggestion {
                matched_rule_id: rule_id,
                matched_rule_name: rule_name,
                dest_library_id: dest_lib_id,
                dest_library_name: eval_out.target_library_name.unwrap_or_default(),
                dest_root_folder_id: dest_rf_id,
                dest_root_folder_path: eval_out.target_root_folder_path.unwrap_or_default(),
                suggested_label,
                suggested_folder_path,
                collision_level,
                auto_move_job_id: None,
            },
            eval_out.evaluation.auto_move_on_retag,
        )))
    }

    async fn evaluate_retag_routing_suggestion(
        &self,
        id: VersionTargetId,
        media_item_id: MediaItemId,
        detail: &VersionTargetDetail,
    ) -> Result<Option<RoutingSuggestion>, CoreError> {
        let Some((mut suggestion, auto_move_on_retag)) = self
            .evaluate_routing_suggestion_readonly(id, media_item_id, detail, RoutingStage::Retag)
            .await?
        else {
            return Ok(None);
        };

        let cfg = load_media_management_config(&self.config_store).await?;
        if auto_move_on_retag
            && !cfg.read_only_mode
            && suggestion.collision_level == CollisionLevel::None
            && let Some(ref jobs) = self.jobs
        {
            let move_req = MoveTargetRequest {
                version_target_id: id,
                dest_library_id: suggestion.dest_library_id,
                dest_root_folder_id: suggestion.dest_root_folder_id,
                dest_folder_path: None,
                new_label: None,
                new_edition: None,
                new_tag_ids: None,
                move_files: true,
                collision_action: MoveCollisionAction::Fail,
                routing_mode: None,
                routed_by_rule_id: Some(Some(suggestion.matched_rule_id)),
            };
            if let Ok(payload) = serde_json::to_value(&move_req)
                && let Ok(enqueued) = jobs
                    .enqueue(EnqueueJobRequest {
                        kind: JOB_TARGET_MOVE.to_string(),
                        queue_class: QueueClass::DiskIo,
                        dedup_key: Some(target_move_dedup_key(id.as_i64())),
                        priority: 0,
                        payload,
                        max_attempts: 1,
                        created_by_user_id: None,
                    })
                    .await
            {
                suggestion.auto_move_job_id = Some(enqueued.job_id);
            }
        }

        Ok(Some(suggestion))
    }

    pub async fn delete_media_item(
        &self,
        id: MediaItemId,
        delete_files: bool,
        add_import_exclusion: bool,
    ) -> Result<(), CoreError> {
        let now = Utc::now().fixed_offset();
        let target_ids_to_lock: Vec<VersionTargetId> = version_targets::Entity::find()
            .filter(version_targets::Column::MediaItemId.eq(id.as_i64()))
            .all(self.db.read().conn())
            .await?
            .into_iter()
            .map(|t| VersionTargetId::new(t.id))
            .collect();
        let _target_locks = self.target_locks.lock_targets(target_ids_to_lock).await;

        let disk_plan = if delete_files {
            let mm_cfg = load_media_management_config(&self.config_store).await?;
            if mm_cfg.read_only_mode {
                return Err(CoreError::Forbidden(
                    "Read-Only Safe Mode is enabled; deleting media files from disk is blocked"
                        .to_string(),
                ));
            }
            let deletions = self.collect_disk_deletions_for_media(id).await?;
            Some((mm_cfg, deletions))
        } else {
            None
        };

        if let Some((mm_cfg, deletions)) = disk_plan {
            delete_disk_files(&mm_cfg, deletions).await?;
        }

        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let Some(item) = media_items::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Media item {} not found",
                            id.as_i64()
                        )));
                    };

                    let targets = version_targets::Entity::find()
                        .filter(version_targets::Column::MediaItemId.eq(item.id))
                        .all(tx)
                        .await?;
                    let rf_ids: Vec<i64> = targets
                        .iter()
                        .map(|t| t.root_folder_id)
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect();
                    let mut rf_map: HashMap<i64, String> = HashMap::with_capacity(rf_ids.len());
                    for chunk in rf_ids.chunks(SQL_IN_CHUNK_SIZE) {
                        for rf in root_folders::Entity::find()
                            .filter(root_folders::Column::Id.is_in(chunk.to_vec()))
                            .all(tx)
                            .await?
                        {
                            rf_map.insert(rf.id, rf.path);
                        }
                    }

                    if add_import_exclusion {
                        record_import_exclusion_in_tx(tx, &item, now).await?;
                    }

                    media_items::Entity::delete_by_id(item.id).exec(tx).await?;

                    for t in &targets {
                        if let Some(root_str) = rf_map.get(&t.root_folder_id)
                            && let Ok((target_dir, _)) =
                                resolve_target_base_dir(Path::new(root_str), &t.folder_path)
                        {
                            let path_str = target_dir.to_string_lossy().to_string();
                            OutboxDispatcher::enqueue_in_tx_debounced(
                                tx,
                                OutboxEventInput {
                                    topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                                    dedup_key: Some(hash_dedup_key("ms_refresh:delete", &path_str)),
                                    payload: json!({
                                        "event": "delete",
                                        "library_id": LibraryId::new(t.library_id),
                                        "media_item_id": MediaItemId::new(item.id),
                                        "version_target_id": VersionTargetId::new(t.id),
                                        "path": path_str,
                                    }),
                                },
                                MEDIA_SERVER_REFRESH_DEBOUNCE_SECS,
                            )
                            .await?;
                        }
                    }

                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                            dedup_key: None,
                            payload: json!({
                                "event": "delete",
                                "title": item.title,
                                "message": format!("Deleted '{}' from library", item.title),
                                "media_item_id": MediaItemId::new(item.id),
                                "delete_files": delete_files,
                            }),
                        },
                    )
                    .await?;

                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: id,
            reason: "media.deleted".to_string(),
        });
        Ok(())
    }

    pub async fn delete_target(
        &self,
        id: VersionTargetId,
        delete_files: bool,
        add_import_exclusion: bool,
    ) -> Result<(), CoreError> {
        let now = Utc::now().fixed_offset();
        let _target_lock = self.target_locks.lock_target(id).await;

        let disk_plan = if delete_files {
            let mm_cfg = load_media_management_config(&self.config_store).await?;
            if mm_cfg.read_only_mode {
                return Err(CoreError::Forbidden(
                    "Read-Only Safe Mode is enabled; deleting media files from disk is blocked"
                        .to_string(),
                ));
            }
            let deletions = self.collect_disk_deletions_for_target(id).await?;
            Some((mm_cfg, deletions))
        } else {
            None
        };

        if let Some((mm_cfg, deletions)) = disk_plan {
            delete_disk_files(&mm_cfg, deletions).await?;
        }

        let media_item_id = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let Some(target) = version_targets::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Version target {} not found",
                            id.as_i64()
                        )));
                    };
                    let item_id = target.media_item_id;
                    let target_library_id = target.library_id;
                    let target_label = target.label.clone();
                    let refresh_path = if let Some(rf) =
                        root_folders::Entity::find_by_id(target.root_folder_id)
                            .one(tx)
                            .await?
                    {
                        resolve_target_base_dir(Path::new(&rf.path), &target.folder_path)
                            .ok()
                            .map(|(dir, _)| dir.to_string_lossy().to_string())
                    } else {
                        None
                    };
                    let item_opt = media_items::Entity::find_by_id(item_id).one(tx).await?;
                    let item_title = item_opt
                        .as_ref()
                        .map(|m| m.title.clone())
                        .unwrap_or_else(|| format!("Media #{item_id}"));

                    if add_import_exclusion
                        && let Some(ref item) = item_opt
                    {
                        record_import_exclusion_in_tx(tx, item, now).await?;
                    }

                    version_targets::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await?;

                    let remaining = version_targets::Entity::find()
                        .filter(version_targets::Column::MediaItemId.eq(item_id))
                        .count(tx)
                        .await?;
                    if remaining == 0 {
                        media_items::Entity::delete_by_id(item_id).exec(tx).await?;
                    }

                    if let Some(ref path_str) = refresh_path {
                        OutboxDispatcher::enqueue_in_tx_debounced(
                            tx,
                            OutboxEventInput {
                                topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                                dedup_key: Some(hash_dedup_key("ms_refresh:delete", path_str)),
                                payload: json!({
                                    "event": "delete",
                                    "library_id": LibraryId::new(target_library_id),
                                    "media_item_id": MediaItemId::new(item_id),
                                    "version_target_id": id,
                                    "path": path_str,
                                }),
                            },
                            MEDIA_SERVER_REFRESH_DEBOUNCE_SECS,
                        )
                        .await?;
                    }
                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                            dedup_key: None,
                            payload: json!({
                                "event": "delete",
                                "title": item_title,
                                "message": format!(
                                    "Deleted '{}' ({}) from library",
                                    item_title, target_label
                                ),
                                "media_item_id": MediaItemId::new(item_id),
                                "version_target_id": id,
                                "delete_files": delete_files,
                            }),
                        },
                    )
                    .await?;

                    Ok::<_, CoreError>(MediaItemId::new(item_id))
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id,
            reason: "target.deleted".to_string(),
        });
        Ok(())
    }

    async fn collect_disk_deletions_for_media(
        &self,
        media_item_id: MediaItemId,
    ) -> Result<Vec<DiskFileDeletion>, CoreError> {
        let conn = self.db.read().conn();
        if media_items::Entity::find_by_id(media_item_id.as_i64())
            .one(conn)
            .await?
            .is_none()
        {
            return Err(CoreError::NotFound(format!(
                "Media item {} not found",
                media_item_id.as_i64()
            )));
        }
        let targets = version_targets::Entity::find()
            .filter(version_targets::Column::MediaItemId.eq(media_item_id.as_i64()))
            .all(conn)
            .await?;
        collect_disk_deletions_for_targets(conn, &targets).await
    }

    async fn collect_disk_deletions_for_target(
        &self,
        target_id: VersionTargetId,
    ) -> Result<Vec<DiskFileDeletion>, CoreError> {
        let conn = self.db.read().conn();
        let Some(target) = version_targets::Entity::find_by_id(target_id.as_i64())
            .one(conn)
            .await?
        else {
            return Err(CoreError::NotFound(format!(
                "Version target {} not found",
                target_id.as_i64()
            )));
        };
        collect_disk_deletions_for_targets(conn, &[target]).await
    }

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
        let now = Utc::now().fixed_offset();
        let rescore_files = input.quality_profile_id.is_some();

        // Phase 1: commit target metadata and tag updates in a single fast write_tx
        // (without holding the SQLite writer lock across 500 rollup recomputations).
        let updated_targets_with_profiles: Vec<(i64, Option<i64>)> = self
            .db
            .write_tx(|tx| {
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
                            .all(tx)
                            .await?;
                        targets.append(&mut batch);
                    }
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
                        let media_ids: Vec<i64> = targets
                            .iter()
                            .map(|t| t.media_item_id)
                            .collect::<BTreeSet<_>>()
                            .into_iter()
                            .collect();
                        for media_chunk in media_ids.chunks(SQL_IN_CHUNK_SIZE) {
                            let existing_same_label = version_targets::Entity::find()
                                .filter(version_targets::Column::MediaItemId.is_in(media_chunk.to_vec()))
                                .filter(version_targets::Column::Label.eq(new_label))
                                .all(tx)
                                .await?;
                            for sibling in existing_same_label {
                                if !selected_set.contains(&sibling.id)
                                    && batch_keys.contains(&(sibling.library_id, sibling.media_item_id))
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
                        if let Some(avail) = input.minimum_availability {
                            active.minimum_availability = Set(avail.as_str().to_string());
                        }
                        active.updated_at = Set(now);
                        active.update(tx).await?;

                        if !remove_tags.is_empty() {
                            let rm_raw: Vec<i64> =
                                remove_tags.iter().map(|tg| tg.as_i64()).collect();
                            for rm_chunk in rm_raw.chunks(SQL_IN_CHUNK_SIZE) {
                                version_target_tags::Entity::delete_many()
                                    .filter(version_target_tags::Column::VersionTargetId.eq(tid))
                                    .filter(
                                        version_target_tags::Column::TagId.is_in(rm_chunk.to_vec()),
                                    )
                                    .exec(tx)
                                    .await?;
                            }
                        }
                        for tag_id in &add_tags {
                            match version_target_tags::Entity::insert(
                                version_target_tags::ActiveModel {
                                    version_target_id: Set(tid),
                                    tag_id: Set(tag_id.as_i64()),
                                },
                            )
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
                        pairs.push((tid, effective_pid));
                    }

                    Ok::<_, CoreError>(pairs)
                })
            })
            .await?;

        // Phase 2: recompute target rollups in small chunked write_tx batches so other writers
        // can interleave cleanly on SQLite.
        for chunk in updated_targets_with_profiles.chunks(BULK_ROLLUP_CHUNK_SIZE) {
            let chunk_vec = chunk.to_vec();
            let ruleset = Arc::clone(&ruleset);
            self.db
                .write_tx(|tx| {
                    Box::pin(async move {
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
                            recompute_target_rollups_with_options(
                                tx,
                                VersionTargetId::new(tid),
                                profile_opt,
                                Some(ruleset.as_ref()),
                                rescore_files,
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
        for row in &rows {
            self.events.publish(DomainEvent::MediaUpdated {
                media_item_id: MediaItemId::new(row.media_item_id),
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
            .filter(version_targets::Column::QualityProfileId.eq(profile_id.as_i64()))
            .order_by_asc(version_targets::Column::Id)
            .all(self.db.read().conn())
            .await?
            .into_iter()
            .map(|t| t.id)
            .collect();

        let mut updated = 0usize;
        for chunk in target_ids.chunks(CUTOFF_RECOMPUTE_CHUNK_SIZE) {
            let chunk_vec = chunk.to_vec();
            let ruleset = Arc::clone(&ruleset);
            let chunk_updated = self
                .db
                .write_tx(|tx| {
                    Box::pin(async move {
                        let Some(profile) =
                            load_domain_quality_profile_in_tx(tx, profile_id).await?
                        else {
                            return Ok::<_, CoreError>(0);
                        };
                        let targets = version_targets::Entity::find()
                            .filter(version_targets::Column::Id.is_in(chunk_vec))
                            .filter(
                                version_targets::Column::QualityProfileId.eq(profile_id.as_i64()),
                            )
                            .all(tx)
                            .await?;
                        let mut count = 0usize;
                        for t in targets {
                            recompute_target_rollups_with_options(
                                tx,
                                VersionTargetId::new(t.id),
                                Some(&profile),
                                Some(ruleset.as_ref()),
                                true,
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


pub(super) struct DiskFileDeletion {
    pub(super) root_path: PathBuf,
    pub(super) target_dir: PathBuf,
    pub(super) file_path: PathBuf,
}

async fn seed_target_episodes_in_tx(
    tx: &sea_orm::DatabaseTransaction,
    target_id: i64,
    item_id: i64,
    monitor_preset: marquee_domain::MonitorPreset,
    now_utc: chrono::DateTime<Utc>,
) -> Result<(), CoreError> {
    let ep_rows = episodes::Entity::find()
        .filter(episodes::Column::MediaItemId.eq(item_id))
        .all(tx)
        .await?;
    let latest_season = ep_rows
        .iter()
        .map(|e| e.season_number)
        .filter(|&s| s > 0)
        .max();
    let vte_models: Vec<version_target_episodes::ActiveModel> = ep_rows
        .into_iter()
        .map(|ep| {
            let ep_mon = evaluate_monitor_preset(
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
    for chunk in vte_models.chunks(MAX_BATCH_INPUT) {
        version_target_episodes::Entity::insert_many(chunk.to_vec())
            .exec(tx)
            .await?;
    }
    Ok(())
}

async fn collect_disk_deletions_for_targets(
    conn: &DatabaseConnection,
    targets: &[version_targets::Model],
) -> Result<Vec<DiskFileDeletion>, CoreError> {
    if targets.is_empty() {
        return Ok(Vec::new());
    }
    let rf_ids: Vec<i64> = targets
        .iter()
        .map(|t| t.root_folder_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut rf_map: HashMap<i64, String> = HashMap::with_capacity(rf_ids.len());
    for chunk in rf_ids.chunks(SQL_IN_CHUNK_SIZE) {
        for r in root_folders::Entity::find()
            .filter(root_folders::Column::Id.is_in(chunk.to_vec()))
            .all(conn)
            .await?
        {
            rf_map.insert(r.id, r.path);
        }
    }

    let target_ids: Vec<i64> = targets.iter().map(|t| t.id).collect();
    let mut files = Vec::new();
    for chunk in target_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let mut batch = media_files::Entity::find()
            .filter(media_files::Column::VersionTargetId.is_in(chunk.to_vec()))
            .all(conn)
            .await?;
        files.append(&mut batch);
    }

    let mut files_by_target: HashMap<i64, Vec<String>> = HashMap::new();
    for f in files {
        files_by_target
            .entry(f.version_target_id)
            .or_default()
            .push(f.relative_path);
    }

    let mut out = Vec::new();
    for t in targets {
        let Some(root_str) = rf_map.get(&t.root_folder_id) else {
            continue;
        };
        let root_path = PathBuf::from(root_str);
        if !tokio::fs::try_exists(&root_path).await.unwrap_or(false) {
            continue;
        }
        let (target_dir, _) = resolve_target_base_dir(&root_path, &t.folder_path)?;
        for rel in files_by_target.remove(&t.id).unwrap_or_default() {
            let file_path = target_dir.join(&rel);
            out.push(DiskFileDeletion {
                root_path: root_path.clone(),
                target_dir: target_dir.clone(),
                file_path,
            });
        }
    }
    Ok(out)
}

pub(super) async fn delete_disk_files(
    mm_cfg: &MediaManagementConfig,
    deletions: Vec<DiskFileDeletion>,
) -> Result<(), CoreError> {
    if deletions.is_empty() {
        return Ok(());
    }
    if mm_cfg.read_only_mode {
        return Err(CoreError::validation(
            "Cannot delete media files while Read-Only Safe Mode is enabled",
            Some("delete_files"),
        ));
    }

    let recycle_bin = mm_cfg
        .recycle_bin_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let prune_empty = mm_cfg.delete_empty_folders;

    tokio::task::spawn_blocking(move || {
        for d in deletions {
            if let Ok(meta) = std::fs::symlink_metadata(&d.file_path) {
                if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                    return Err(CoreError::validation(
                        format!(
                            "Refusing to delete non-regular or symlink path '{}'",
                            d.file_path.display()
                        ),
                        Some("delete_files"),
                    ));
                }
                let safe_path = ensure_within_root(&d.root_path, &d.file_path)?;
                if let Some(ref rb) = recycle_bin {
                    move_to_recycle_bin(&safe_path, &d.root_path, Path::new(rb))?;
                } else if let Err(err) = std::fs::remove_file(&safe_path)
                    && err.kind() != std::io::ErrorKind::NotFound
                {
                    return Err(CoreError::Internal(anyhow::anyhow!(
                        "Failed to delete '{}': {err}",
                        safe_path.display()
                    )));
                }
                if prune_empty {
                    if let Some(parent) = safe_path.parent() {
                        prune_empty_dirs_up_to(parent, &d.root_path);
                    }
                    prune_empty_dirs_up_to(&d.target_dir, &d.root_path);
                }
            }
        }
        Ok::<_, CoreError>(())
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("Disk deletion task failed: {e}")))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use marquee_db::DbPools;
    use marquee_db::entities::outbox_events;
    use marquee_domain::{MinimumAvailability, MonitorPreset, SourceKind};
    use tempfile::TempDir;

    use crate::catalog::UpsertMovieInput;
    use crate::crypto::SecretKey;
    use crate::libraries::CreateLibraryInput;
    use crate::runtime::AppRuntime;
    use crate::targets::UpsertMediaFileInput;

    async fn setup_runtime() -> (TempDir, Arc<AppRuntime>) {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("targets_unit.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = DbPools::connect_and_migrate(&url).await.unwrap();
        let key = Arc::new(SecretKey::ephemeral_for_tests());
        let rt = Arc::new(AppRuntime::new(pools, key));
        (dir, rt)
    }

    #[tokio::test]
    async fn duplicate_target_label_conflicts_and_deletes_emit_outbox_events() {
        let (dir, rt) = setup_runtime().await;
        let movies_dir = dir.path().join("movies");
        std::fs::create_dir_all(&movies_dir).unwrap();

        let lib = rt
            .libraries
            .create(CreateLibraryInput {
                name: "Movies".to_string(),
                media_type: MediaType::Movie,
                default_quality_profile_id: None,
                scan_quality_profile_mode: marquee_domain::ScanProfileMode::None,
                scan_quality_profile_id: None,
                scan_label_mode: marquee_domain::ScanLabelMode::Auto,
                scan_custom_label: None,
                default_monitor_preset: MonitorPreset::All,
                default_minimum_availability: MinimumAvailability::Released,
                default_use_season_folders: false,
                monitor_on_scan: true,
                enabled: true,
                is_default: false,
                root_folders: vec![movies_dir.to_string_lossy().to_string()],
                default_tag_ids: vec![],
            })
            .await
            .unwrap();
        let rf_id = lib.root_folders[0].id;

        let item = rt
            .catalog
            .upsert_movie(UpsertMovieInput {
                title: "Blade Runner".to_string(),
                year: Some(1982),
                overview: None,
                status: None,
                poster_url: None,
                backdrop_url: None,
                runtime_mins: Some(117),
                content_rating: None,
                original_language: Some("en".to_string()),
                collection_id: None,
                in_cinemas_date: None,
                digital_release_date: None,
                physical_release_date: None,
                external_ids: vec![],
                aliases: vec![],
                genres: vec![],
                synced_now: false,
            })
            .await
            .unwrap();

        let t1 = rt
            .targets
            .create_target(CreateVersionTargetInput {
                media_item_id: item.id,
                library_id: lib.id,
                root_folder_id: rf_id,
                label: "Default".to_string(),
                folder_path: "Blade Runner (1982)".to_string(),
                quality_profile_id: None,
                monitored: true,
                monitor_preset: MonitorPreset::All,
                edition: None,
                preferred_language: None,
                minimum_availability: MinimumAvailability::Released,
                use_season_folders: false,
                source_kind: SourceKind::Manual,
                tag_ids: vec![],
                inherit_library_defaults: false,
            })
            .await
            .unwrap();

        // Duplicate (library_id, media_item_id, label) must return CoreError::Conflict.
        let dup = rt
            .targets
            .create_target(CreateVersionTargetInput {
                media_item_id: item.id,
                library_id: lib.id,
                root_folder_id: rf_id,
                label: "Default".to_string(),
                folder_path: "Blade Runner (1982) Alt".to_string(),
                quality_profile_id: None,
                monitored: true,
                monitor_preset: MonitorPreset::All,
                edition: None,
                preferred_language: None,
                minimum_availability: MinimumAvailability::Released,
                use_season_folders: false,
                source_kind: SourceKind::Manual,
                tag_ids: vec![],
                inherit_library_defaults: false,
            })
            .await;
        assert!(matches!(dup, Err(CoreError::Conflict(_))));

        // Attach a file and delete it -> must emit delete refresh + delete notification.
        let mf = rt
            .targets
            .upsert_media_file(UpsertMediaFileInput {
                version_target_id: t1.summary.id,
                relative_path: "Blade Runner (1982).mkv".to_string(),
                size_bytes: 1_000_000,
                part_number: None,
                resolution: Some("1080p".to_string()),
                video_codec: None,
                hdr_format: None,
                audio_codec: None,
                audio_channels: None,
                audio_languages: None,
                subtitle_languages: None,
                release_group: None,
                quality_source: None,
                quality_tier: Some("Bluray-1080p".to_string()),
                custom_format_score: Some(0),
                edition: None,
                original_filename: None,
                media_info_json: None,
                episode_ids: vec![],
            })
            .await
            .unwrap();
        rt.targets.remove_media_file(mf.id).await.unwrap();

        let events_after_file_del = outbox_events::Entity::find()
            .all(rt.db.read().conn())
            .await
            .unwrap();
        assert!(events_after_file_del.iter().any(|e| {
            e.topic == OUTBOX_TOPIC_MEDIA_SERVER_REFRESH && e.payload_json.contains("\"delete\"")
        }));
        assert!(events_after_file_del.iter().any(|e| {
            e.topic == OUTBOX_TOPIC_NOTIFICATION_DISPATCH && e.payload_json.contains("\"delete\"")
        }));

        // Deleting target also emits delete refresh + delete notification.
        rt.targets
            .delete_target(t1.summary.id, false, false)
            .await
            .unwrap();
        let events_after_target_del = outbox_events::Entity::find()
            .all(rt.db.read().conn())
            .await
            .unwrap();
        assert!(
            events_after_target_del
                .iter()
                .filter(|e| e.topic == OUTBOX_TOPIC_NOTIFICATION_DISPATCH)
                .count()
                >= 2
        );
    }

    #[tokio::test]
    async fn bulk_update_targets_chunks_rollups_across_multiple_batches() {
        let (dir, rt) = setup_runtime().await;
        let movies_dir = dir.path().join("bulk_movies");
        std::fs::create_dir_all(&movies_dir).unwrap();

        let lib = rt
            .libraries
            .create(CreateLibraryInput {
                name: "Bulk Movies".to_string(),
                media_type: MediaType::Movie,
                default_quality_profile_id: None,
                scan_quality_profile_mode: marquee_domain::ScanProfileMode::None,
                scan_quality_profile_id: None,
                scan_label_mode: marquee_domain::ScanLabelMode::Auto,
                scan_custom_label: None,
                default_monitor_preset: MonitorPreset::All,
                default_minimum_availability: MinimumAvailability::Released,
                default_use_season_folders: false,
                monitor_on_scan: true,
                enabled: true,
                is_default: false,
                root_folders: vec![movies_dir.to_string_lossy().to_string()],
                default_tag_ids: vec![],
            })
            .await
            .unwrap();
        let rf_id = lib.root_folders[0].id;

        // Create 25 targets (> BULK_ROLLUP_CHUNK_SIZE = 20) to exercise multi-chunk rollups.
        let mut target_ids = Vec::new();
        for i in 0..25 {
            let item = rt
                .catalog
                .upsert_movie(UpsertMovieInput {
                    title: format!("Bulk Film {i}"),
                    year: Some(2000 + i),
                    overview: None,
                    status: None,
                    poster_url: None,
                    backdrop_url: None,
                    runtime_mins: Some(100),
                    content_rating: None,
                    original_language: None,
                    collection_id: None,
                    in_cinemas_date: None,
                    digital_release_date: None,
                    physical_release_date: None,
                    external_ids: vec![],
                    aliases: vec![],
                    genres: vec![],
                    synced_now: false,
                })
                .await
                .unwrap();
            let t = rt
                .targets
                .create_target(CreateVersionTargetInput {
                    media_item_id: item.id,
                    library_id: lib.id,
                    root_folder_id: rf_id,
                    label: "Default".to_string(),
                    folder_path: format!("Bulk Film {i}"),
                    quality_profile_id: None,
                    monitored: true,
                    monitor_preset: MonitorPreset::All,
                    edition: None,
                    preferred_language: None,
                    minimum_availability: MinimumAvailability::Released,
                    use_season_folders: false,
                    source_kind: SourceKind::Manual,
                    tag_ids: vec![],
                    inherit_library_defaults: false,
                })
                .await
                .unwrap();
            target_ids.push(t.summary.id);
        }

        let updated = rt
            .targets
            .bulk_update_targets(BulkUpdateTargetsInput {
                target_ids,
                monitored: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(updated.len(), 25);
        assert!(updated.iter().all(|t| !t.monitored));
    }
}
