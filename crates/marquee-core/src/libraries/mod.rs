//! Library, root folder, and virtual library management owned by [`LibraryService`].
//!
//! Owns `LibraryService`, DTOs, submodule wiring for `crud`, `root_folders`, `validation`, and
//! `virtual_libraries`. Does *not* own read-only browsing or virtual library rule evaluation
//! (`crate::read_models::ReadModelService`).
//! Invariants: PG advisory locks guard default-library and root-folder overlap uniqueness;
//! deletions fire `TargetLifecycleHook`s and publish post-commit `DomainEvent`s.

mod crud;
mod root_folders;
pub(crate) mod validation;
mod virtual_libraries;

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use marquee_db::DbPools;
use marquee_db::entities::{
    libraries, library_default_tags, root_folders as root_folders_entity, tags,
};
use marquee_domain::{
    LibraryId, MediaType, MinimumAvailability, MonitorPreset, QualityProfileId, RootFolderId,
    ScanLabelMode, ScanProfileMode, TagId,
};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder};
use serde::Serialize;

use crate::config_store::ConfigStore;
use crate::error::CoreError;
use crate::events::EventBus;
use crate::hooks::TargetLifecycleHook;

pub(crate) use virtual_libraries::vl_to_view;

pub(super) const MAX_ROOT_FOLDERS_PER_LIBRARY: usize = 64;
pub(super) const SQL_IN_CHUNK_SIZE: usize = 500;
pub(crate) const ROOT_FOLDERS_GLOBAL_LOCK: &str = "root_folders:global";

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

/// Resolves the inherited default quality profile for a library given a series' `series_type`.
///
/// For `SeriesType::Daily` (`"daily"`), prefers `default_daily_quality_profile_id` before falling
/// back to `default_quality_profile_id`.
pub(crate) fn resolve_library_default_profile_id(
    lib: &libraries::Model,
    series_type: Option<&str>,
) -> Option<QualityProfileId> {
    let is_daily = series_type.is_some_and(|st| st.trim().eq_ignore_ascii_case("daily"));
    if is_daily {
        lib.default_daily_quality_profile_id
            .or(lib.default_quality_profile_id)
            .map(QualityProfileId::new)
    } else {
        lib.default_quality_profile_id.map(QualityProfileId::new)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct LibraryView {
    pub id: LibraryId,
    pub name: String,
    pub media_type: MediaType,
    pub default_quality_profile_id: Option<QualityProfileId>,
    pub default_daily_quality_profile_id: Option<QualityProfileId>,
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
    pub default_daily_quality_profile_id: Option<QualityProfileId>,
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
    pub default_daily_quality_profile_id: Option<Option<QualityProfileId>>,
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

/// Application service managing libraries, root folders, and virtual libraries.
#[derive(Clone)]
pub struct LibraryService {
    pub(super) db: DbPools,
    pub(super) data_dir: Option<PathBuf>,
    pub(super) config_store: Option<ConfigStore>,
    pub(super) events: Option<EventBus>,
    pub(super) target_hooks: Vec<Arc<dyn TargetLifecycleHook>>,
}

impl LibraryService {
    pub fn new(db: DbPools) -> Self {
        Self {
            db,
            data_dir: None,
            config_store: None,
            events: None,
            target_hooks: Vec::new(),
        }
    }

    pub fn with_data_dir(mut self, data_dir: PathBuf) -> Self {
        self.data_dir = Some(data_dir);
        self
    }

    pub fn with_config_store(mut self, config_store: ConfigStore) -> Self {
        self.config_store = Some(config_store);
        self
    }

    pub fn with_events(mut self, events: EventBus) -> Self {
        self.events = Some(events);
        self
    }

    pub fn with_target_hook(mut self, hook: Arc<dyn TargetLifecycleHook>) -> Self {
        self.target_hooks.push(hook);
        self
    }
}

pub(super) async fn hydrate_libraries<C: ConnectionTrait>(
    conn: &C,
    libs: Vec<libraries::Model>,
) -> Result<Vec<LibraryView>, CoreError> {
    let lib_ids: Vec<i64> = libs.iter().map(|l| l.id).collect();
    let mut roots_by_lib: HashMap<i64, Vec<RootFolderView>> = HashMap::new();
    for chunk in lib_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let roots = root_folders_entity::Entity::find()
            .filter(root_folders_entity::Column::LibraryId.is_in(chunk.iter().copied()))
            .order_by_asc(root_folders_entity::Column::Path)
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
            default_daily_quality_profile_id: l
                .default_daily_quality_profile_id
                .map(QualityProfileId::new),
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
