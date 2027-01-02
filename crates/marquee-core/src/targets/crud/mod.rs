//! Version target CRUD (`create_target*`, `get_target`, `list_targets`) and episode seeding.
//!
//! Owns target creation, hydration, listing, and `seed_target_episodes_in_tx`, plus submodule
//! wiring for `update` and `routing_eval`. Does *not* own bulk ops, delete, or relocation.
//! Invariant: inherits library defaults for non-scan sources and reads exclusively via `ReadDb` on GETs.

mod routing_eval;
mod update;

#[cfg(test)]
mod tests;


use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use marquee_domain::{
    QualityProfileId,
    RoutingMode, RoutingRuleId, RoutingStage, SourceKind, VersionTargetId,
};
use sea_orm::sea_query::{Expr, ExprTrait, Query};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};

use marquee_db::entities::{
    collections, episodes, libraries, library_default_tags, media_items, root_folders,
    version_target_episodes, version_target_tags, version_targets,
};
use marquee_db::rollups::{
    load_domain_quality_profile_in_tx, recompute_target_rollups,
};
use marquee_db::{PageRequest, Paginated};

use crate::catalog::evaluate_monitor_preset;
use crate::error::{CoreError, is_foreign_key_violation, is_unique_violation};
use crate::events::DomainEvent;
use crate::media_fs::{
    create_dir_all_with_perms, load_media_management_config, resolve_target_dir,
};
use crate::targets::{MAX_BATCH_INPUT, TargetService};
use crate::targets::types::{
    CreateVersionTargetInput, TargetListFilter, VersionTargetDetail, VersionTargetSummary,
};
use crate::targets::validation::{
    canonical_relative_folder_key, clean_opt_len, dedup_tag_ids, ensure_folder_within_root,
    load_target_episodes, load_target_files, load_target_tags, load_targets_tags_map,
    model_to_target_summary, validate_folder_path, validate_label, validate_preferred_language,
    verify_tags_exist,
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
            .write_tx_retry(|tx| {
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

                    // Acquire folder + exclusion advisory locks ONCE upfront BEFORE duplicate-label
                    // and sibling-folder collision checks (prevents TOCTOU and chained advisory locks).
                    let canon_folder = canonical_relative_folder_key(&folder_path, &rf.path);
                    let will_clear_exclusions =
                        matches!(input.source_kind, SourceKind::Manual | SourceKind::ArrApi);
                    let (excl_plan, mut advisory_keys) = if will_clear_exclusions {
                        let (plan, keys) =
                            crate::targets::exclusions::exclusion_lock_keys_for_item_tx(
                                tx, &item, true,
                            )
                            .await?;
                        (Some(plan), keys)
                    } else {
                        (None, Vec::new())
                    };
                    advisory_keys.push(format!("catalog:media:{}", item.id));
                    advisory_keys.push(format!("target:folder:{}:{canon_folder}", rf.id));
                    let advisory_refs: Vec<&str> =
                        advisory_keys.iter().map(String::as_str).collect();
                    marquee_db::acquire_tx_advisory_locks(tx, &advisory_refs).await?;
                    // Re-verify item still exists under `catalog:media:{item.id}` so a concurrent
                    // merge deleting `source_id` returns 404 NotFound instead of an FK violation,
                    // and verify live external IDs match the pre-lock exclusion plan.
                    let Some(item) = media_items::Entity::find_by_id(item.id).one(tx).await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Media item {} not found",
                            item.id
                        )));
                    };
                    let excl_lock = match excl_plan {
                        Some(plan) => {
                            Some(plan.verify_into_witness_tx(tx, &item, &advisory_keys).await?)
                        }
                        None => None,
                    };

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
                    } else if input.inherit_library_defaults {
                        if input.source_kind == SourceKind::Scan {
                            match lib.scan_quality_profile_mode.as_str() {
                                "library_default" => {
                                    let series_type = if item.media_type == "series" {
                                        marquee_db::entities::series_details::Entity::find_by_id(
                                            item.id,
                                        )
                                        .one(tx)
                                        .await?
                                        .map(|sd| sd.series_type)
                                    } else {
                                        None
                                    };
                                    crate::libraries::resolve_library_default_profile_id(
                                        &lib,
                                        series_type.as_deref(),
                                    )
                                }
                                "explicit" => lib
                                    .scan_quality_profile_id
                                    .or(lib.default_quality_profile_id)
                                    .map(QualityProfileId::new),
                                _ => None, // "none": keep existing files without assigning a profile
                            }
                        } else {
                            let series_type = if item.media_type == "series" {
                                marquee_db::entities::series_details::Entity::find_by_id(item.id)
                                    .one(tx)
                                    .await?
                                    .map(|sd| sd.series_type)
                            } else {
                                None
                            };
                            crate::libraries::resolve_library_default_profile_id(
                                &lib,
                                series_type.as_deref(),
                            )
                        }
                    } else {
                        None
                    };

                    // Reject cross-item folder collisions AND duplicate same-item targets under a
                    // different label with identical (edition, preferred_language, quality_profile_id).
                    let norm_edition = edition.as_deref().map(|s| s.trim().to_ascii_lowercase());
                    let norm_lang = preferred_language.as_deref().map(|s| s.trim().to_ascii_lowercase());
                    let resolved_pid_raw = resolved_profile_id.map(QualityProfileId::as_i64);

                    type SiblingFolderRow = (
                        i64,
                        i64,
                        i64,
                        String,
                        String,
                        Option<String>,
                        Option<String>,
                        Option<i64>,
                    );
                    let rf_siblings: Vec<SiblingFolderRow> = version_targets::Entity::find()
                        .select_only()
                        .column(version_targets::Column::Id)
                        .column(version_targets::Column::MediaItemId)
                        .column(version_targets::Column::LibraryId)
                        .column(version_targets::Column::Label)
                        .column(version_targets::Column::FolderPath)
                        .column(version_targets::Column::Edition)
                        .column(version_targets::Column::PreferredLanguage)
                        .column(version_targets::Column::QualityProfileId)
                        .filter(version_targets::Column::RootFolderId.eq(rf.id))
                        .into_tuple()
                        .all(tx)
                        .await?;
                    for (
                        _sib_id,
                        sib_media_item_id,
                        sib_library_id,
                        sib_label,
                        sib_folder_raw,
                        sib_edition,
                        sib_lang,
                        sib_pid,
                    ) in rf_siblings
                    {
                        if canonical_relative_folder_key(&sib_folder_raw, &rf.path) != canon_folder
                        {
                            continue;
                        }
                        if sib_media_item_id != item.id {
                            return Err(CoreError::Conflict(format!(
                                "Folder '{folder_path}' in root folder '{}' is already assigned to another media item",
                                rf.path
                            )));
                        }
                        if sib_library_id == lib.id
                            && sib_edition.as_deref().map(|s| s.trim().to_ascii_lowercase())
                                == norm_edition
                            && sib_lang.as_deref().map(|s| s.trim().to_ascii_lowercase())
                                == norm_lang
                            && sib_pid == resolved_pid_raw
                        {
                            return Err(CoreError::Conflict(format!(
                                "An identical version target already exists for this media item in library '{}' under label '{}'",
                                lib.name, sib_label
                            )));
                        }
                    }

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
                    let inherit_tags = input
                        .inherit_library_default_tags
                        .unwrap_or(input.inherit_library_defaults);
                    if inherit_tags {
                        let lib_tags = library_default_tags::Entity::find()
                            .filter(library_default_tags::Column::LibraryId.eq(lib.id))
                            .all(tx)
                            .await?;
                        for lt in lib_tags {
                            all_tag_ids.insert(lt.tag_id);
                        }
                    }

                    // Clear exclusions before `version_targets::insert` using the upfront
                    // advisory locks acquired at the top of the transaction.
                    if let Some(ref lock) = excl_lock {
                        crate::targets::exclusions::clear_import_exclusions_for_item_unlocked_tx(
                            tx, &item, lock,
                        )
                        .await?;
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
                        monitor_new_items: Set(input.monitor_new_items.as_str().to_string()),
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

                    // Backfill default library/root folder/profile on a collection created during
                    // initial movie metadata refresh before any version target existed.
                    if let Some(cid) = item.collection_id
                        && let Some(col_row) = collections::Entity::find_by_id(cid).one(tx).await?
                        && col_row.library_id.is_none()
                    {
                        let mut active_col: collections::ActiveModel = col_row.into();
                        active_col.library_id = Set(Some(lib.id));
                        active_col.root_folder_id = Set(Some(rf.id));
                        if active_col.quality_profile_id.as_ref().is_none() {
                            active_col.quality_profile_id =
                                Set(resolved_profile_id.map(QualityProfileId::as_i64));
                        }
                        active_col.update(tx).await?;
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
        self.get_target_inner(id, true).await
    }

    async fn get_target_inner(
        &self,
        id: VersionTargetId,
        eval_reconcile_routing: bool,
    ) -> Result<VersionTargetDetail, CoreError> {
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
        if eval_reconcile_routing && detail.summary.routing_mode == RoutingMode::Auto {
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

    /// Lightweight `ReadDb` lookup returning `(media_item_id, library_id, media_type)` for
    /// Arr v3 `MediaCover` scope enforcement without loading episodes or files.
    pub async fn get_target_scope_info(
        &self,
        id: VersionTargetId,
    ) -> Result<Option<(marquee_domain::MediaItemId, marquee_domain::LibraryId, marquee_domain::MediaType)>, CoreError> {
        let conn = self.db.read().conn();
        let Some(target) = version_targets::Entity::find_by_id(id.as_i64())
            .select_only()
            .column(version_targets::Column::MediaItemId)
            .column(version_targets::Column::LibraryId)
            .into_tuple::<(i64, i64)>()
            .one(conn)
            .await?
        else {
            return Ok(None);
        };
        let Some(media_type_str) = media_items::Entity::find_by_id(target.0)
            .select_only()
            .column(media_items::Column::MediaType)
            .into_tuple::<String>()
            .one(conn)
            .await?
        else {
            return Ok(None);
        };
        let media_type = media_type_str
            .parse::<marquee_domain::MediaType>()
            .unwrap_or(marquee_domain::MediaType::Movie);
        Ok(Some((
            marquee_domain::MediaItemId::new(target.0),
            marquee_domain::LibraryId::new(target.1),
            media_type,
        )))
    }

    /// Resolves the effective quality profile's `default_label` for a newly created target using
    /// the same `series_type` (daily vs. standard) and `scan_quality_profile_mode` rules as
    /// `create_target_with_routing`.
    pub async fn resolve_default_label_for_new_target(
        &self,
        media_item_id: marquee_domain::MediaItemId,
        library_id: marquee_domain::LibraryId,
        explicit_profile_id: Option<QualityProfileId>,
        inherit_library_defaults: bool,
        source_kind: SourceKind,
    ) -> Result<Option<String>, CoreError> {
        let conn = self.db.read().conn();
        let effective_pid = if let Some(pid) = explicit_profile_id {
            Some(pid)
        } else if inherit_library_defaults {
            let Some(lib) = libraries::Entity::find_by_id(library_id.as_i64())
                .one(conn)
                .await?
            else {
                return Ok(None);
            };
            let item_mt = media_items::Entity::find_by_id(media_item_id.as_i64())
                .select_only()
                .column(media_items::Column::MediaType)
                .into_tuple::<String>()
                .one(conn)
                .await?;
            let series_type = if item_mt.as_deref() == Some("series") {
                marquee_db::entities::series_details::Entity::find_by_id(media_item_id.as_i64())
                    .one(conn)
                    .await?
                    .map(|sd| sd.series_type)
            } else {
                None
            };
            if source_kind == SourceKind::Scan {
                match lib.scan_quality_profile_mode.as_str() {
                    "library_default" => crate::libraries::resolve_library_default_profile_id(
                        &lib,
                        series_type.as_deref(),
                    ),
                    "explicit" => lib
                        .scan_quality_profile_id
                        .or(lib.default_quality_profile_id)
                        .map(QualityProfileId::new),
                    _ => None,
                }
            } else {
                crate::libraries::resolve_library_default_profile_id(&lib, series_type.as_deref())
            }
        } else {
            None
        };
        let Some(pid) = effective_pid else {
            return Ok(None);
        };
        Ok(marquee_db::entities::quality_profiles::Entity::find_by_id(pid.as_i64())
            .select_only()
            .column(marquee_db::entities::quality_profiles::Column::DefaultLabel)
            .into_tuple::<Option<String>>()
            .one(conn)
            .await?
            .flatten()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()))
    }

}

pub(super) async fn seed_target_episodes_in_tx(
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

