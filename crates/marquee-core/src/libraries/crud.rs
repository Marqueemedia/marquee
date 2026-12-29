//! Library CRUD operations, default-library promotion, and lifecycle hook dispatch.
//!
//! Owns `LibraryService::{list, get, create, update, delete}`.
//! Does *not* own root-folder add/delete (`root_folders`), virtual libraries (`virtual_libraries`),
//! or batch hydration (`hydrate_libraries` in `libraries/mod.rs`).
//! Invariants: acquires `library_default:{media_type}` (and `root_folders:global` on create) PG
//! advisory locks; `delete` blocks active downloads and fires `TargetLifecycleHook`s.

use std::collections::{BTreeSet, HashSet};
use std::path::Path;

use chrono::Utc;
use marquee_db::{
    PgLockExt, acquire_tx_advisory_locks,
    entities::{
        libraries, library_default_tags, library_routing_rules, media_items, root_folders,
        tracked_downloads, version_targets,
    },
};
use marquee_domain::{
    LibraryId, MediaItemId, MediaType, QualityProfileId, ScanLabelMode, ScanProfileMode, TagId,
    VersionTargetId,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set,
};

use super::validation::{
    check_root_folder_lexical_overlap_sync, ensure_no_root_folder_overlap_async,
    ensure_quality_profile_exists, ensure_tags_exist, insert_library_default_tags,
    load_configured_recycle_bin_path, validate_library_name, validate_root_folder_path_async,
    validate_scan_custom_label,
};
use super::{
    CreateLibraryInput, LibraryService, LibraryView, MAX_ROOT_FOLDERS_PER_LIBRARY,
    ROOT_FOLDERS_GLOBAL_LOCK, SQL_IN_CHUNK_SIZE, UpdateLibraryInput, hydrate_libraries,
};
use crate::error::{CoreError, is_foreign_key_violation, is_unique_violation};

const ACTIVE_DOWNLOAD_STATES: [&str; 2] = ["relocating", "importing"];

impl LibraryService {
    pub async fn list(&self) -> Result<Vec<LibraryView>, CoreError> {
        let libs = libraries::Entity::find()
            .order_by_asc(libraries::Column::Name)
            .all(self.db.read().conn())
            .await?;
        if libs.is_empty() {
            return Ok(Vec::new());
        }
        hydrate_libraries(self.db.read().conn(), libs).await
    }

    pub async fn get(&self, id: LibraryId) -> Result<LibraryView, CoreError> {
        let Some(lib) = libraries::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
        else {
            return Err(CoreError::NotFound(format!(
                "Library {} not found",
                id.as_i64()
            )));
        };
        hydrate_libraries(self.db.read().conn(), vec![lib])
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| CoreError::NotFound(format!("Library {} not found", id.as_i64())))
    }

    pub async fn create(&self, input: CreateLibraryInput) -> Result<LibraryView, CoreError> {
        let name = validate_library_name(&input.name)?;

        if input.is_default && !input.enabled {
            return Err(CoreError::validation(
                "A disabled library cannot be set as the default",
                Some("is_default"),
            ));
        }

        if input.default_daily_quality_profile_id.is_some()
            && input.media_type != MediaType::Series
        {
            return Err(CoreError::validation(
                "default_daily_quality_profile_id is only supported for 'series' libraries",
                Some("default_daily_quality_profile_id"),
            ));
        }

        if input.scan_quality_profile_mode == ScanProfileMode::Explicit
            && input.scan_quality_profile_id.is_none()
        {
            return Err(CoreError::validation(
                "scan_quality_profile_id is required when scan_quality_profile_mode is 'explicit'",
                Some("scan_quality_profile_id"),
            ));
        }

        let scan_custom_label = validate_scan_custom_label(input.scan_custom_label.as_deref())?;
        if input.scan_label_mode == ScanLabelMode::Custom && scan_custom_label.is_none() {
            return Err(CoreError::validation(
                "scan_custom_label is required when scan_label_mode is 'custom'",
                Some("scan_custom_label"),
            ));
        }

        if input.root_folders.len() > MAX_ROOT_FOLDERS_PER_LIBRARY {
            return Err(CoreError::validation(
                format!("Cannot specify more than {MAX_ROOT_FOLDERS_PER_LIBRARY} root folders"),
                Some("root_folders"),
            ));
        }

        let mut clean_roots: Vec<String> = Vec::new();
        for raw in input.root_folders {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let validated =
                validate_root_folder_path_async(&raw, self.data_dir.as_deref(), "root_folders")
                    .await?;
            if clean_roots.contains(&validated) {
                continue;
            }
            ensure_no_root_folder_overlap_async(&validated, &clean_roots, "root_folders").await?;
            clean_roots.push(validated);
        }

        if !clean_roots.is_empty() {
            // Perform lexical + canonical symlink overlap checks outside write_tx.
            let pre_existing_roots: Vec<String> = root_folders::Entity::find()
                .select_only()
                .column(root_folders::Column::Path)
                .into_tuple::<String>()
                .all(self.db.read().conn())
                .await?;
            for candidate in &clean_roots {
                ensure_no_root_folder_overlap_async(
                    candidate,
                    &pre_existing_roots,
                    "root_folders",
                )
                .await?;
            }
            if let Some(ref bin) =
                load_configured_recycle_bin_path(self.config_store.as_ref()).await?
            {
                for root in &clean_roots {
                    crate::media_fs::ensure_recycle_bin_disjoint_from_root_async(
                        Path::new(bin),
                        Path::new(root),
                        "root_folders",
                    )
                    .await?;
                }
            }
        }

        let tag_ids: Vec<i64> = input
            .default_tag_ids
            .into_iter()
            .map(TagId::as_i64)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let now = Utc::now().fixed_offset();
        let default_lock_key = format!("library_default:{}", input.media_type.as_str());
        let lib_id = self
            .db
            .write_tx(|tx| {
                let name = name.clone();
                let scan_custom_label = scan_custom_label.clone();
                let clean_roots = clean_roots.clone();
                let tag_ids = tag_ids.clone();
                let default_lock_key = default_lock_key.clone();
                Box::pin(async move {
                    let mut lock_keys = vec![default_lock_key.as_str()];
                    if !clean_roots.is_empty() {
                        lock_keys.push(ROOT_FOLDERS_GLOBAL_LOCK);
                    }
                    acquire_tx_advisory_locks(tx, &lock_keys).await?;

                    ensure_quality_profile_exists(
                        tx,
                        input.default_quality_profile_id,
                        input.media_type,
                        "default_quality_profile_id",
                    )
                    .await?;
                    ensure_quality_profile_exists(
                        tx,
                        input.default_daily_quality_profile_id,
                        MediaType::Series,
                        "default_daily_quality_profile_id",
                    )
                    .await?;
                    ensure_quality_profile_exists(
                        tx,
                        input.scan_quality_profile_id,
                        input.media_type,
                        "scan_quality_profile_id",
                    )
                    .await?;

                    if !clean_roots.is_empty() {
                        let existing_roots: Vec<String> = root_folders::Entity::find()
                            .select_only()
                            .column(root_folders::Column::Path)
                            .into_tuple::<String>()
                            .all(tx)
                            .await?;
                        for candidate in &clean_roots {
                            check_root_folder_lexical_overlap_sync(
                                candidate,
                                &existing_roots,
                                "root_folders",
                            )?;
                        }
                    }

                    let media_type_str = input.media_type.as_str();
                    let has_existing_default = libraries::Entity::find()
                        .filter(libraries::Column::MediaType.eq(media_type_str))
                        .filter(libraries::Column::IsDefault.eq(true))
                        .one(tx)
                        .await?
                        .is_some();
                    let effective_is_default = if input.enabled {
                        input.is_default || !has_existing_default
                    } else {
                        false
                    };
                    if effective_is_default && has_existing_default {
                        libraries::Entity::update_many()
                            .col_expr(
                                libraries::Column::IsDefault,
                                sea_orm::sea_query::Expr::value(false),
                            )
                            .filter(libraries::Column::MediaType.eq(media_type_str))
                            .filter(libraries::Column::IsDefault.eq(true))
                            .exec(tx)
                            .await?;
                    }

                    let lib = libraries::ActiveModel {
                        name: Set(name.clone()),
                        media_type: Set(media_type_str.to_string()),
                        default_quality_profile_id: Set(input
                            .default_quality_profile_id
                            .map(QualityProfileId::as_i64)),
                        default_daily_quality_profile_id: Set(input
                            .default_daily_quality_profile_id
                            .map(QualityProfileId::as_i64)),
                        scan_quality_profile_mode: Set(input
                            .scan_quality_profile_mode
                            .as_str()
                            .to_string()),
                        scan_quality_profile_id: Set(input
                            .scan_quality_profile_id
                            .map(QualityProfileId::as_i64)),
                        scan_label_mode: Set(input.scan_label_mode.as_str().to_string()),
                        scan_custom_label: Set(scan_custom_label),
                        default_monitor_preset: Set(input
                            .default_monitor_preset
                            .as_str()
                            .to_string()),
                        default_minimum_availability: Set(input
                            .default_minimum_availability
                            .as_str()
                            .to_string()),
                        default_use_season_folders: Set(input.default_use_season_folders),
                        monitor_on_scan: Set(input.monitor_on_scan),
                        enabled: Set(input.enabled),
                        is_default: Set(effective_is_default),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(format!("Library '{name}' already exists"))
                        } else if is_foreign_key_violation(&e) {
                            CoreError::validation(
                                "Referenced quality profile does not exist",
                                Some("default_quality_profile_id"),
                            )
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    for (idx, path) in clean_roots.into_iter().enumerate() {
                        root_folders::ActiveModel {
                            library_id: Set(lib.id),
                            path: Set(path.clone()),
                            is_default: Set(idx == 0),
                            created_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await
                        .map_err(|e| {
                            if is_unique_violation(&e) {
                                CoreError::Conflict(format!(
                                    "Root folder '{path}' is already configured"
                                ))
                            } else {
                                CoreError::from(e)
                            }
                        })?;
                    }

                    if !tag_ids.is_empty() {
                        ensure_tags_exist(tx, &tag_ids).await?;
                        insert_library_default_tags(tx, lib.id, &tag_ids).await?;
                    }

                    Ok::<_, CoreError>(LibraryId::new(lib.id))
                })
            })
            .await?;

        if input.media_type == MediaType::Anime
            && let Err(err) = crate::bootstrap::seed_anime_profiles_if_needed(&self.db).await
        {
            tracing::warn!(
                library_id = lib_id.as_i64(),
                error = %err,
                "Failed seeding default anime quality profiles after creating anime library"
            );
        }

        self.get(lib_id).await
    }

    pub async fn update(
        &self,
        id: LibraryId,
        input: UpdateLibraryInput,
    ) -> Result<LibraryView, CoreError> {
        let now = Utc::now().fixed_offset();
        let existing_media_type = libraries::Entity::find_by_id(id.as_i64())
            .select_only()
            .column(libraries::Column::MediaType)
            .into_tuple::<String>()
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Library {} not found", id.as_i64())))?;
        let default_lock_key = format!("library_default:{existing_media_type}");

        self.db
            .write_tx_retry(|tx| {
                let input = input.clone();
                let default_lock_key = default_lock_key.clone();
                Box::pin(async move {
                    acquire_tx_advisory_locks(tx, &[default_lock_key.as_str()]).await?;

                    let Some(existing) = libraries::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Library {} not found",
                            id.as_i64()
                        )));
                    };
                    let lib_media_type: MediaType = existing.media_type.parse()?;

                    let effective_mode = input
                        .scan_quality_profile_mode
                        .map(|m| m.as_str().to_string())
                        .unwrap_or_else(|| existing.scan_quality_profile_mode.clone());
                    let effective_scan_qp = match input.scan_quality_profile_id {
                        Some(qp) => qp.map(QualityProfileId::as_i64),
                        None => existing.scan_quality_profile_id,
                    };
                    if effective_mode == ScanProfileMode::Explicit.as_str()
                        && effective_scan_qp.is_none()
                    {
                        return Err(CoreError::validation(
                            "scan_quality_profile_id is required when scan_quality_profile_mode is 'explicit'",
                            Some("scan_quality_profile_id"),
                        ));
                    }

                    let effective_label_mode = input
                        .scan_label_mode
                        .map(|m| m.as_str().to_string())
                        .unwrap_or_else(|| existing.scan_label_mode.clone());
                    let next_custom_label = match input.scan_custom_label {
                        Some(raw) => Some(validate_scan_custom_label(raw.as_deref())?),
                        None => None,
                    };
                    let effective_custom_label = match &next_custom_label {
                        Some(v) => v.as_deref(),
                        None => existing.scan_custom_label.as_deref(),
                    };
                    if effective_label_mode == ScanLabelMode::Custom.as_str()
                        && effective_custom_label.is_none()
                    {
                        return Err(CoreError::validation(
                            "scan_custom_label is required when scan_label_mode is 'custom'",
                            Some("scan_custom_label"),
                        ));
                    }

                    let effective_enabled = input.enabled.unwrap_or(existing.enabled);
                    if input.is_default == Some(true) && !effective_enabled {
                        return Err(CoreError::validation(
                            "A disabled library cannot be set as the default",
                            Some("is_default"),
                        ));
                    }
                    let was_default = existing.is_default;
                    let was_enabled = existing.enabled;
                    let media_type_str = existing.media_type.clone();
                    let next_is_default = if !effective_enabled {
                        false
                    } else if let Some(explicit) = input.is_default {
                        explicit
                    } else if !was_enabled && effective_enabled {
                        let has_other_default = libraries::Entity::find()
                            .filter(libraries::Column::MediaType.eq(&media_type_str))
                            .filter(libraries::Column::IsDefault.eq(true))
                            .filter(libraries::Column::Id.ne(id.as_i64()))
                            .one(tx)
                            .await?
                            .is_some();
                        !has_other_default
                    } else {
                        was_default
                    };

                    if next_is_default && !was_default {
                        libraries::Entity::update_many()
                            .col_expr(
                                libraries::Column::IsDefault,
                                sea_orm::sea_query::Expr::value(false),
                            )
                            .filter(libraries::Column::MediaType.eq(&media_type_str))
                            .filter(libraries::Column::IsDefault.eq(true))
                            .filter(libraries::Column::Id.ne(id.as_i64()))
                            .exec(tx)
                            .await?;
                    }

                    let mut active: libraries::ActiveModel = existing.into();
                    if let Some(raw_name) = input.name {
                        active.name = Set(validate_library_name(&raw_name)?);
                    }
                    if let Some(qp) = input.default_quality_profile_id {
                        ensure_quality_profile_exists(
                            tx,
                            qp,
                            lib_media_type,
                            "default_quality_profile_id",
                        )
                        .await?;
                        active.default_quality_profile_id = Set(qp.map(QualityProfileId::as_i64));
                    }
                    if let Some(qp) = input.default_daily_quality_profile_id {
                        if qp.is_some() && lib_media_type != MediaType::Series {
                            return Err(CoreError::validation(
                                "default_daily_quality_profile_id is only supported for 'series' libraries",
                                Some("default_daily_quality_profile_id"),
                            ));
                        }
                        ensure_quality_profile_exists(
                            tx,
                            qp,
                            MediaType::Series,
                            "default_daily_quality_profile_id",
                        )
                        .await?;
                        active.default_daily_quality_profile_id =
                            Set(qp.map(QualityProfileId::as_i64));
                    }
                    if let Some(mode) = input.scan_quality_profile_mode {
                        active.scan_quality_profile_mode = Set(mode.as_str().to_string());
                    }
                    if let Some(qp) = input.scan_quality_profile_id {
                        ensure_quality_profile_exists(
                            tx,
                            qp,
                            lib_media_type,
                            "scan_quality_profile_id",
                        )
                        .await?;
                        active.scan_quality_profile_id = Set(qp.map(QualityProfileId::as_i64));
                    }
                    if let Some(label_mode) = input.scan_label_mode {
                        active.scan_label_mode = Set(label_mode.as_str().to_string());
                    }
                    if let Some(custom_label) = next_custom_label {
                        active.scan_custom_label = Set(custom_label);
                    }
                    if let Some(preset) = input.default_monitor_preset {
                        active.default_monitor_preset = Set(preset.as_str().to_string());
                    }
                    if let Some(avail) = input.default_minimum_availability {
                        active.default_minimum_availability = Set(avail.as_str().to_string());
                    }
                    if let Some(season_folders) = input.default_use_season_folders {
                        active.default_use_season_folders = Set(season_folders);
                    }
                    if let Some(monitor_on_scan) = input.monitor_on_scan {
                        active.monitor_on_scan = Set(monitor_on_scan);
                    }
                    if let Some(enabled) = input.enabled {
                        active.enabled = Set(enabled);
                    }
                    if next_is_default != was_default {
                        active.is_default = Set(next_is_default);
                    }
                    active.updated_at = Set(now);

                    active.update(tx).await.map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict("Library name already exists".to_string())
                        } else if is_foreign_key_violation(&e) {
                            CoreError::validation(
                                "Referenced quality profile does not exist",
                                Some("default_quality_profile_id"),
                            )
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    if was_default && !next_is_default {
                        promote_fallback_default_library(tx, &media_type_str, Some(id.as_i64()))
                            .await?;
                    }

                    if let Some(tag_ids_raw) = input.default_tag_ids {
                        let desired_tags: BTreeSet<i64> =
                            tag_ids_raw.into_iter().map(TagId::as_i64).collect();
                        let desired_vec: Vec<i64> = desired_tags.iter().copied().collect();
                        if !desired_vec.is_empty() {
                            ensure_tags_exist(tx, &desired_vec).await?;
                        }
                        let existing_tags: BTreeSet<i64> = library_default_tags::Entity::find()
                            .select_only()
                            .column(library_default_tags::Column::TagId)
                            .filter(library_default_tags::Column::LibraryId.eq(id.as_i64()))
                            .into_tuple::<i64>()
                            .all(tx)
                            .await?
                            .into_iter()
                            .collect();
                        let removed: Vec<i64> =
                            existing_tags.difference(&desired_tags).copied().collect();
                        for chunk in removed.chunks(400) {
                            library_default_tags::Entity::delete_many()
                                .filter(library_default_tags::Column::LibraryId.eq(id.as_i64()))
                                .filter(library_default_tags::Column::TagId.is_in(chunk.to_vec()))
                                .exec(tx)
                                .await?;
                        }
                        let added: Vec<i64> =
                            desired_tags.difference(&existing_tags).copied().collect();
                        if !added.is_empty() {
                            insert_library_default_tags(tx, id.as_i64(), &added).await?;
                        }
                    }

                    Ok::<(), CoreError>(())
                })
            })
            .await?;

        self.get(id).await
    }

    pub async fn delete(&self, id: LibraryId) -> Result<(), CoreError> {
        let existing_media_type = libraries::Entity::find_by_id(id.as_i64())
            .select_only()
            .column(libraries::Column::MediaType)
            .into_tuple::<String>()
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Library {} not found", id.as_i64())))?;
        let default_lock_key = format!("library_default:{existing_media_type}");
        let target_hooks = self.target_hooks.clone();

        let hook_events = self
            .db
            .write_tx_retry(|tx| {
                let default_lock_key = default_lock_key.clone();
                let target_hooks = target_hooks.clone();
                Box::pin(async move {
                    acquire_tx_advisory_locks(tx, &[default_lock_key.as_str()]).await?;

                    let Some(existing) = libraries::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Library {} not found",
                            id.as_i64()
                        )));
                    };
                    let was_default = existing.is_default;
                    let media_type_str = existing.media_type;

                    // Block deletion when admin-managed routing rules still target this library
                    // (matches `delete_root_folder`, prevents `library.delete` from bypassing
                    // `system.settings`, and eliminates unordered PG cascade deadlocks).
                    use sea_orm::PaginatorTrait;
                    let routing_rule_refs = library_routing_rules::Entity::find()
                        .filter(library_routing_rules::Column::TargetLibraryId.eq(id.as_i64()))
                        .count(tx)
                        .await?;
                    if routing_rule_refs > 0 {
                        return Err(CoreError::Conflict(format!(
                            "Cannot delete library because it is referenced by {routing_rule_refs} routing rule(s)"
                        )));
                    }

                    // Canonical PG lock order: lock all affected `version_targets` in ascending
                    // PK order FOR UPDATE before sidecar delete hooks touch `media_requests`.
                    let target_rows: Vec<(i64, i64)> = version_targets::Entity::find()
                        .select_only()
                        .column(version_targets::Column::Id)
                        .column(version_targets::Column::MediaItemId)
                        .filter(version_targets::Column::LibraryId.eq(id.as_i64()))
                        .order_by_asc(version_targets::Column::Id)
                        .lock_exclusive_pg(tx)
                        .into_tuple::<(i64, i64)>()
                        .all(tx)
                        .await?;
                    let target_ids: Vec<i64> = target_rows.iter().map(|(tid, _)| *tid).collect();
                    let affected_item_ids: Vec<i64> = target_rows
                        .iter()
                        .map(|(_, mid)| *mid)
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect();

                    for chunk in target_ids.chunks(SQL_IN_CHUNK_SIZE) {
                        let active_dl = tracked_downloads::Entity::find()
                            .filter(
                                tracked_downloads::Column::VersionTargetId
                                    .is_in(chunk.iter().copied()),
                            )
                            .filter(
                                tracked_downloads::Column::State.is_in(ACTIVE_DOWNLOAD_STATES),
                            )
                            .one(tx)
                            .await?;
                        if active_dl.is_some() {
                            return Err(CoreError::Conflict(
                                "Cannot delete library while an import or target move is in progress"
                                    .to_string(),
                            ));
                        }
                    }

                    let mut hook_events = Vec::new();
                    for &tid in &target_ids {
                        for hook in &target_hooks {
                            hook_events.extend(
                                hook.before_target_deleted_tx(tx, VersionTargetId::new(tid))
                                    .await?,
                            );
                        }
                    }

                    // Determine orphaned media items after deleting this library's targets.
                    let mut orphaned_item_ids = Vec::new();
                    for chunk in affected_item_ids.chunks(SQL_IN_CHUNK_SIZE) {
                        let remaining_in_other_libs: HashSet<i64> =
                            version_targets::Entity::find()
                                .select_only()
                                .column(version_targets::Column::MediaItemId)
                                .distinct()
                                .filter(
                                    version_targets::Column::MediaItemId
                                        .is_in(chunk.iter().copied()),
                                )
                                .filter(version_targets::Column::LibraryId.ne(id.as_i64()))
                                .into_tuple::<i64>()
                                .all(tx)
                                .await?
                                .into_iter()
                                .collect();
                        for &mid in chunk {
                            if !remaining_in_other_libs.contains(&mid) {
                                orphaned_item_ids.push(mid);
                            }
                        }
                    }

                    for &mid in &orphaned_item_ids {
                        for hook in &target_hooks {
                            hook_events.extend(
                                hook.before_media_deleted_tx(tx, MediaItemId::new(mid))
                                    .await?,
                            );
                        }
                    }

                    version_targets::Entity::delete_many()
                        .filter(version_targets::Column::LibraryId.eq(id.as_i64()))
                        .exec(tx)
                        .await?;

                    let res = libraries::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await
                        .map_err(|e| {
                            if is_foreign_key_violation(&e) {
                                CoreError::Conflict(
                                    "Cannot delete library while new targets are being added"
                                        .to_string(),
                                )
                            } else {
                                CoreError::from(e)
                            }
                        })?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Library {} not found",
                            id.as_i64()
                        )));
                    }

                    if was_default {
                        promote_fallback_default_library(tx, &media_type_str, None).await?;
                    }

                    for chunk in orphaned_item_ids.chunks(SQL_IN_CHUNK_SIZE) {
                        media_items::Entity::delete_many()
                            .filter(media_items::Column::Id.is_in(chunk.iter().copied()))
                            .exec(tx)
                            .await?;
                    }

                    Ok::<_, CoreError>(hook_events)
                })
            })
            .await?;

        if let Some(ref events) = self.events {
            for ev in hook_events {
                events.publish(ev);
            }
        }
        Ok(())
    }
}

async fn promote_fallback_default_library(
    tx: &sea_orm::DatabaseTransaction,
    media_type: &str,
    exclude_id: Option<i64>,
) -> Result<(), CoreError> {
    let has_default = libraries::Entity::find()
        .filter(libraries::Column::MediaType.eq(media_type))
        .filter(libraries::Column::IsDefault.eq(true))
        .one(tx)
        .await?
        .is_some();
    if has_default {
        return Ok(());
    }
    let mut query = libraries::Entity::find()
        .filter(libraries::Column::MediaType.eq(media_type))
        .filter(libraries::Column::Enabled.eq(true))
        .order_by_asc(libraries::Column::Id);
    if let Some(ex) = exclude_id {
        query = query.filter(libraries::Column::Id.ne(ex));
    }
    if let Some(next_lib) = query.one(tx).await? {
        let mut active: libraries::ActiveModel = next_lib.into();
        active.is_default = Set(true);
        active.update(tx).await?;
    }
    Ok(())
}
