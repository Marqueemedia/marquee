//! Library, root folder, and virtual library management owned by [`LibraryService`].
//!
//! Owns CRUD, root-folder validation, and virtual library persistence.
//! Read-only library browsing and virtual library rule evaluation live in
//! [`crate::read_models::ReadModelService`].

mod virtual_libraries;

pub(crate) use virtual_libraries::vl_to_view;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseBackend, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, Set,
};
use serde::Serialize;

use marquee_db::{
    DbPools,
    entities::{
        libraries, library_default_tags, media_items, quality_profiles, root_folders, settings,
        tags, version_targets,
    },
};
use marquee_domain::{
    LibraryId, MediaType, MinimumAvailability, MonitorPreset, QualityProfileId, RootFolderId,
    ScanLabelMode, ScanProfileMode, TagId,
};

use crate::error::{CoreError, is_foreign_key_violation, is_unique_violation};

const MAX_ROOT_FOLDERS_PER_LIBRARY: usize = 64;
const SQL_IN_CHUNK_SIZE: usize = 500;

fn validate_library_name(raw: &str) -> Result<String, CoreError> {
    let clean = raw.trim();
    let chars = clean.chars().count();
    if chars == 0 || chars > 128 {
        return Err(CoreError::validation(
            "Library name must be between 1 and 128 characters",
            Some("name"),
        ));
    }
    if clean.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Library name must not contain control characters",
            Some("name"),
        ));
    }
    Ok(clean.to_string())
}

fn validate_scan_custom_label(raw: Option<&str>) -> Result<Option<String>, CoreError> {
    let Some(val) = raw else {
        return Ok(None);
    };
    let clean = val.trim();
    if clean.is_empty() {
        return Ok(None);
    }
    if clean.chars().count() > 64 {
        return Err(CoreError::validation(
            "Custom version label must be 64 characters or fewer",
            Some("scan_custom_label"),
        ));
    }
    if clean.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Custom version label must not contain control characters",
            Some("scan_custom_label"),
        ));
    }
    Ok(Some(clean.to_string()))
}

fn validate_root_folder_path(
    raw: &str,
    data_dir: Option<&Path>,
    field: &str,
) -> Result<String, CoreError> {
    let clean = raw.trim();
    let chars = clean.chars().count();
    if chars == 0 || chars > 512 {
        return Err(CoreError::validation(
            "Root folder path must be between 1 and 512 characters",
            Some(field),
        ));
    }
    crate::media_fs::validate_non_root_non_system_path(clean, data_dir, field)
}

async fn load_configured_recycle_bin_path(db: &DbPools) -> Result<Option<String>, CoreError> {
    let row = settings::Entity::find_by_id(crate::media_fs::CONFIG_KEY_MEDIA_MANAGEMENT)
        .one(db.read().conn())
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let parsed: marquee_domain::naming::MediaManagementConfig =
        match serde_json::from_str(&row.value_text) {
            Ok(v) => v,
            Err(_) => return Ok(None),
        };
    Ok(parsed
        .recycle_bin_path
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty()))
}

#[derive(Debug, Clone, Serialize)]
pub struct LibraryTagRef {
    pub id: TagId,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RootFolderView {
    pub id: RootFolderId,
    pub library_id: LibraryId,
    pub path: String,
    pub is_default: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LibraryView {
    pub id: LibraryId,
    pub name: String,
    pub media_type: MediaType,
    pub default_quality_profile_id: Option<QualityProfileId>,
    pub scan_quality_profile_mode: ScanProfileMode,
    pub scan_quality_profile_id: Option<QualityProfileId>,
    pub scan_label_mode: ScanLabelMode,
    pub scan_custom_label: Option<String>,
    pub default_monitor_preset: MonitorPreset,
    pub default_minimum_availability: MinimumAvailability,
    pub default_use_season_folders: bool,
    pub monitor_on_scan: bool,
    pub enabled: bool,
    pub is_default: bool,
    pub root_folders: Vec<RootFolderView>,
    pub default_tags: Vec<LibraryTagRef>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct CreateLibraryInput {
    pub name: String,
    pub media_type: MediaType,
    pub default_quality_profile_id: Option<QualityProfileId>,
    pub scan_quality_profile_mode: ScanProfileMode,
    pub scan_quality_profile_id: Option<QualityProfileId>,
    pub scan_label_mode: ScanLabelMode,
    pub scan_custom_label: Option<String>,
    pub default_monitor_preset: MonitorPreset,
    pub default_minimum_availability: MinimumAvailability,
    pub default_use_season_folders: bool,
    pub monitor_on_scan: bool,
    pub enabled: bool,
    pub is_default: bool,
    pub root_folders: Vec<String>,
    pub default_tag_ids: Vec<TagId>,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateLibraryInput {
    pub name: Option<String>,
    pub default_quality_profile_id: Option<Option<QualityProfileId>>,
    pub scan_quality_profile_mode: Option<ScanProfileMode>,
    pub scan_quality_profile_id: Option<Option<QualityProfileId>>,
    pub scan_label_mode: Option<ScanLabelMode>,
    pub scan_custom_label: Option<Option<String>>,
    pub default_monitor_preset: Option<MonitorPreset>,
    pub default_minimum_availability: Option<MinimumAvailability>,
    pub default_use_season_folders: Option<bool>,
    pub monitor_on_scan: Option<bool>,
    pub enabled: Option<bool>,
    pub is_default: Option<bool>,
    pub default_tag_ids: Option<Vec<TagId>>,
}

#[derive(Clone)]
pub struct LibraryService {
    db: DbPools,
    data_dir: Option<PathBuf>,
}

impl LibraryService {
    pub fn new(db: DbPools) -> Self {
        Self { db, data_dir: None }
    }

    pub fn with_data_dir(mut self, data_dir: PathBuf) -> Self {
        self.data_dir = Some(data_dir);
        self
    }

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
        let mut views = hydrate_libraries(self.db.read().conn(), vec![lib]).await?;
        Ok(views.remove(0))
    }

    pub async fn create(&self, input: CreateLibraryInput) -> Result<LibraryView, CoreError> {
        let name = validate_library_name(&input.name)?;

        if input.is_default && !input.enabled {
            return Err(CoreError::validation(
                "A disabled library cannot be set as the default",
                Some("is_default"),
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

        let mut clean_roots = Vec::new();
        let mut seen_roots = BTreeSet::new();
        for raw in input.root_folders {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let validated =
                validate_root_folder_path(trimmed, self.data_dir.as_deref(), "root_folders")?;
            if seen_roots.insert(validated.clone()) {
                clean_roots.push(validated);
            }
        }
        if !clean_roots.is_empty()
            && let Some(ref bin) = load_configured_recycle_bin_path(&self.db).await?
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
        let tag_ids: Vec<i64> = input
            .default_tag_ids
            .into_iter()
            .map(TagId::as_i64)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let now = Utc::now().fixed_offset();
        let lib_id = self
            .db
            .write_tx(|tx| {
                let name = name.clone();
                let scan_custom_label = scan_custom_label.clone();
                let clean_roots = clean_roots.clone();
                let tag_ids = tag_ids.clone();
                Box::pin(async move {
                    ensure_quality_profile_exists(
                        tx,
                        input.default_quality_profile_id,
                        "default_quality_profile_id",
                    )
                    .await?;
                    ensure_quality_profile_exists(
                        tx,
                        input.scan_quality_profile_id,
                        "scan_quality_profile_id",
                    )
                    .await?;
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
        self.db
            .write_tx(|tx| {
                let input = input.clone();
                Box::pin(async move {
                    let Some(existing) = libraries::Entity::find_by_id(id.as_i64()).one(tx).await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Library {} not found",
                            id.as_i64()
                        )));
                    };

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
                        let clean = validate_library_name(&raw_name)?;
                        active.name = Set(clean);
                    }
                    if let Some(qp) = input.default_quality_profile_id {
                        ensure_quality_profile_exists(tx, qp, "default_quality_profile_id").await?;
                        active.default_quality_profile_id =
                            Set(qp.map(QualityProfileId::as_i64));
                    }
                    if let Some(mode) = input.scan_quality_profile_mode {
                        active.scan_quality_profile_mode = Set(mode.as_str().to_string());
                    }
                    if let Some(qp) = input.scan_quality_profile_id {
                        ensure_quality_profile_exists(tx, qp, "scan_quality_profile_id").await?;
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

                    if was_default && !effective_enabled {
                        promote_fallback_default_library(tx, &media_type_str, Some(id.as_i64()))
                            .await?;
                    }

                    if let Some(tag_ids_raw) = input.default_tag_ids {
                        let tag_ids: Vec<i64> = tag_ids_raw
                            .into_iter()
                            .map(TagId::as_i64)
                            .collect::<BTreeSet<_>>()
                            .into_iter()
                            .collect();
                        library_default_tags::Entity::delete_many()
                            .filter(library_default_tags::Column::LibraryId.eq(id.as_i64()))
                            .exec(tx)
                            .await?;
                        if !tag_ids.is_empty() {
                            ensure_tags_exist(tx, &tag_ids).await?;
                            insert_library_default_tags(tx, id.as_i64(), &tag_ids).await?;
                        }
                    }

                    Ok::<(), CoreError>(())
                })
            })
            .await?;

        self.get(id).await
    }

    pub async fn delete(&self, id: LibraryId) -> Result<(), CoreError> {
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let Some(existing) = libraries::Entity::find_by_id(id.as_i64()).one(tx).await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Library {} not found",
                            id.as_i64()
                        )));
                    };
                    let was_default = existing.is_default;
                    let media_type_str = existing.media_type;

                    // Collect media_items referenced by this library before deleting its targets
                    // so we can clean up items that no longer belong to any library.
                    let affected_item_ids: Vec<i64> = version_targets::Entity::find()
                        .select_only()
                        .column(version_targets::Column::MediaItemId)
                        .distinct()
                        .filter(version_targets::Column::LibraryId.eq(id.as_i64()))
                        .into_tuple::<i64>()
                        .all(tx)
                        .await?;

                    // Delete version_targets before deleting the library so cascading
                    // root_folders deletion does not collide with fk_vt_root_folder (RESTRICT).
                    version_targets::Entity::delete_many()
                        .filter(version_targets::Column::LibraryId.eq(id.as_i64()))
                        .exec(tx)
                        .await?;

                    let res = libraries::Entity::delete_by_id(id.as_i64()).exec(tx).await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Library {} not found",
                            id.as_i64()
                        )));
                    }

                    if was_default {
                        promote_fallback_default_library(tx, &media_type_str, None).await?;
                    }

                    // Remove orphaned media_items that have no remaining version_targets in any
                    // other library (matches TargetService::delete_target cleanup semantics).
                    for chunk in affected_item_ids.chunks(SQL_IN_CHUNK_SIZE) {
                        let still_referenced: HashSet<i64> = version_targets::Entity::find()
                            .select_only()
                            .column(version_targets::Column::MediaItemId)
                            .distinct()
                            .filter(version_targets::Column::MediaItemId.is_in(chunk.to_vec()))
                            .into_tuple::<i64>()
                            .all(tx)
                            .await?
                            .into_iter()
                            .collect();
                        let orphaned: Vec<i64> = chunk
                            .iter()
                            .copied()
                            .filter(|mid| !still_referenced.contains(mid))
                            .collect();
                        if !orphaned.is_empty() {
                            media_items::Entity::delete_many()
                                .filter(media_items::Column::Id.is_in(orphaned))
                                .exec(tx)
                                .await?;
                        }
                    }
                    Ok(())
                })
            })
            .await
    }

    pub async fn add_root_folder(
        &self,
        library_id: LibraryId,
        path: &str,
        is_default: bool,
    ) -> Result<RootFolderView, CoreError> {
        let clean = validate_root_folder_path(path, self.data_dir.as_deref(), "path")?;
        if let Some(ref bin) = load_configured_recycle_bin_path(&self.db).await? {
            crate::media_fs::ensure_recycle_bin_disjoint_from_root_async(
                Path::new(bin),
                Path::new(&clean),
                "path",
            )
            .await?;
        }

        let now = Utc::now().fixed_offset();
        let inserted = self
            .db
            .write_tx(|tx| {
                let clean = clean.clone();
                Box::pin(async move {
                    let mut lib_query = libraries::Entity::find_by_id(library_id.as_i64());
                    if tx.get_database_backend() == DatabaseBackend::Postgres {
                        lib_query = lib_query.lock_exclusive();
                    }
                    if lib_query.one(tx).await?.is_none() {
                        return Err(CoreError::NotFound(format!(
                            "Library {} not found",
                            library_id.as_i64()
                        )));
                    }

                    let existing_count = root_folders::Entity::find()
                        .filter(root_folders::Column::LibraryId.eq(library_id.as_i64()))
                        .count(tx)
                        .await?;
                    if existing_count >= MAX_ROOT_FOLDERS_PER_LIBRARY as u64 {
                        return Err(CoreError::validation(
                            format!(
                                "Cannot configure more than {MAX_ROOT_FOLDERS_PER_LIBRARY} root folders per library"
                            ),
                            Some("path"),
                        ));
                    }

                    if root_folders::Entity::find()
                        .filter(root_folders::Column::Path.eq(&clean))
                        .one(tx)
                        .await?
                        .is_some()
                    {
                        return Err(CoreError::Conflict(format!(
                            "Root folder '{clean}' already exists"
                        )));
                    }

                    if is_default {
                        root_folders::Entity::update_many()
                            .col_expr(
                                root_folders::Column::IsDefault,
                                sea_orm::sea_query::Expr::value(false),
                            )
                            .filter(root_folders::Column::LibraryId.eq(library_id.as_i64()))
                            .filter(root_folders::Column::IsDefault.eq(true))
                            .exec(tx)
                            .await?;
                    }

                    root_folders::ActiveModel {
                        library_id: Set(library_id.as_i64()),
                        path: Set(clean.clone()),
                        is_default: Set(is_default),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(format!("Root folder '{clean}' already exists"))
                        } else {
                            CoreError::from(e)
                        }
                    })
                })
            })
            .await?;

        Ok(RootFolderView {
            id: RootFolderId::new(inserted.id),
            library_id: LibraryId::new(inserted.library_id),
            path: inserted.path,
            is_default: inserted.is_default,
            created_at: inserted.created_at.with_timezone(&Utc),
        })
    }

    pub async fn delete_root_folder(&self, root_folder_id: RootFolderId) -> Result<(), CoreError> {
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let rule_count = marquee_db::entities::library_routing_rules::Entity::find()
                        .filter(
                            marquee_db::entities::library_routing_rules::Column::TargetRootFolderId
                                .eq(root_folder_id.as_i64()),
                        )
                        .count(tx)
                        .await?;
                    if rule_count > 0 {
                        return Err(CoreError::Conflict(format!(
                            "Cannot delete root folder that is still referenced by {rule_count} routing rule(s)"
                        )));
                    }

                    let res = root_folders::Entity::delete_by_id(root_folder_id.as_i64())
                        .exec(tx)
                        .await
                        .map_err(|e| {
                            if is_foreign_key_violation(&e) {
                                CoreError::Conflict(
                                    "Cannot delete root folder that is still referenced by media targets"
                                        .to_string(),
                                )
                            } else {
                                CoreError::from(e)
                            }
                        })?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Root folder {} not found",
                            root_folder_id.as_i64()
                        )));
                    }
                    Ok(())
                })
            })
            .await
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

async fn ensure_quality_profile_exists(
    tx: &sea_orm::DatabaseTransaction,
    profile_id: Option<QualityProfileId>,
    field: &str,
) -> Result<(), CoreError> {
    let Some(pid) = profile_id else {
        return Ok(());
    };
    if quality_profiles::Entity::find_by_id(pid.as_i64())
        .one(tx)
        .await?
        .is_none()
    {
        return Err(CoreError::validation(
            "Referenced quality profile does not exist",
            Some(field),
        ));
    }
    Ok(())
}

async fn ensure_tags_exist(
    tx: &sea_orm::DatabaseTransaction,
    tag_ids: &[i64],
) -> Result<(), CoreError> {
    let mut found = 0usize;
    for chunk in tag_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let count = tags::Entity::find()
            .filter(tags::Column::Id.is_in(chunk.iter().copied()))
            .count(tx)
            .await?;
        found = found.saturating_add(count as usize);
    }
    if found != tag_ids.len() {
        return Err(CoreError::validation(
            "One or more tag IDs do not exist",
            Some("default_tag_ids"),
        ));
    }
    Ok(())
}

async fn insert_library_default_tags(
    tx: &sea_orm::DatabaseTransaction,
    library_id: i64,
    tag_ids: &[i64],
) -> Result<(), CoreError> {
    for chunk in tag_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let models: Vec<library_default_tags::ActiveModel> = chunk
            .iter()
            .map(|&tid| library_default_tags::ActiveModel {
                library_id: Set(library_id),
                tag_id: Set(tid),
            })
            .collect();
        library_default_tags::Entity::insert_many(models)
            .exec(tx)
            .await?;
    }
    Ok(())
}

async fn hydrate_libraries<C: ConnectionTrait>(
    conn: &C,
    libs: Vec<libraries::Model>,
) -> Result<Vec<LibraryView>, CoreError> {
    let lib_ids: Vec<i64> = libs.iter().map(|l| l.id).collect();
    let mut roots_by_lib: HashMap<i64, Vec<RootFolderView>> = HashMap::new();
    for chunk in lib_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let roots = root_folders::Entity::find()
            .filter(root_folders::Column::LibraryId.is_in(chunk.iter().copied()))
            .order_by_asc(root_folders::Column::Path)
            .all(conn)
            .await?;
        for rf in roots {
            roots_by_lib
                .entry(rf.library_id)
                .or_default()
                .push(RootFolderView {
                    id: RootFolderId::new(rf.id),
                    library_id: LibraryId::new(rf.library_id),
                    path: rf.path,
                    is_default: rf.is_default,
                    created_at: rf.created_at.with_timezone(&Utc),
                });
        }
    }
    for roots in roots_by_lib.values_mut() {
        roots.sort_by(|a, b| a.path.cmp(&b.path));
    }

    let mut tag_links = Vec::new();
    for chunk in lib_ids.chunks(SQL_IN_CHUNK_SIZE) {
        tag_links.extend(
            library_default_tags::Entity::find()
                .filter(library_default_tags::Column::LibraryId.is_in(chunk.iter().copied()))
                .all(conn)
                .await?,
        );
    }
    let tag_ids: Vec<i64> = tag_links
        .iter()
        .map(|l| l.tag_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut tag_map: HashMap<i64, String> = HashMap::new();
    for chunk in tag_ids.chunks(SQL_IN_CHUNK_SIZE) {
        for t in tags::Entity::find()
            .filter(tags::Column::Id.is_in(chunk.iter().copied()))
            .order_by_asc(tags::Column::Name)
            .all(conn)
            .await?
        {
            tag_map.insert(t.id, t.name);
        }
    }
    let mut tags_by_lib: HashMap<i64, Vec<LibraryTagRef>> = HashMap::new();
    for link in tag_links {
        if let Some(name) = tag_map.get(&link.tag_id) {
            tags_by_lib
                .entry(link.library_id)
                .or_default()
                .push(LibraryTagRef {
                    id: TagId::new(link.tag_id),
                    name: name.clone(),
                });
        }
    }

    let mut out = Vec::with_capacity(libs.len());
    for l in libs {
        let mut default_tags = tags_by_lib.remove(&l.id).unwrap_or_default();
        default_tags.sort_by(|a, b| a.name.cmp(&b.name));
        out.push(LibraryView {
            id: LibraryId::new(l.id),
            name: l.name,
            media_type: l.media_type.parse()?,
            default_quality_profile_id: l.default_quality_profile_id.map(QualityProfileId::new),
            scan_quality_profile_mode: l.scan_quality_profile_mode.parse()?,
            scan_quality_profile_id: l.scan_quality_profile_id.map(QualityProfileId::new),
            scan_label_mode: l.scan_label_mode.parse()?,
            scan_custom_label: l.scan_custom_label,
            default_monitor_preset: l.default_monitor_preset.parse()?,
            default_minimum_availability: l.default_minimum_availability.parse()?,
            default_use_season_folders: l.default_use_season_folders,
            monitor_on_scan: l.monitor_on_scan,
            enabled: l.enabled,
            is_default: l.is_default,
            root_folders: roots_by_lib.remove(&l.id).unwrap_or_default(),
            default_tags,
            created_at: l.created_at.with_timezone(&Utc),
            updated_at: l.updated_at.with_timezone(&Utc),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_library_name_and_root_path_handle_cjk_and_control_chars() {
        let cjk = "映画".repeat(64);
        assert!(validate_library_name(&cjk).is_ok());
        assert!(validate_library_name(&format!("{cjk}一")).is_err());
        assert!(validate_library_name("Bad\nLib").is_err());

        assert!(validate_root_folder_path("/data/movies", None, "path").is_ok());
        assert!(validate_root_folder_path("/data/movies\n", None, "path").is_ok()); // trimmed trailing newline
        assert!(validate_root_folder_path("/data/mov\nies", None, "path").is_err());
        assert!(validate_root_folder_path("/data/../etc", None, "path").is_err());
        assert!(validate_root_folder_path("relative/path", None, "path").is_err());
        assert!(validate_root_folder_path("/", None, "path").is_err());
        assert!(validate_root_folder_path("/etc", None, "path").is_err());
        assert!(validate_root_folder_path("/etc/nginx", None, "path").is_err());
        assert!(validate_root_folder_path("/proc/self", None, "path").is_err());
        assert!(
            validate_root_folder_path("/config/backups", Some(Path::new("/config")), "path")
                .is_err()
        );
        assert!(
            validate_root_folder_path("/media/movies", Some(Path::new("/config")), "path").is_ok()
        );
    }
}
