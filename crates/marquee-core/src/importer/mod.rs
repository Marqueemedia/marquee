//! Media file importer, rename/organize engine, and recycle-bin management (`ImportService`).
//!
//! Owns `ImportService`, request/report DTOs, job constants, and submodule wiring for
//! `import_flow`, `organize`, `relocation`, `scan`, `transfer`, `naming`, `jobs`, and `cross_seed`.
//! Does *not* own download-client polling (`acquisition::cdh`) or low-level FS primitives (`media_fs/`).
//! Invariants: serializes per-target mutations via `TargetLockRegistry` and notifies sidecars via `TargetLifecycleHook`.

mod cross_seed;
mod import_flow;
mod jobs;
mod naming;
mod nfo;
mod organize;
mod relocation;
mod scan;
mod transfer;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use marquee_db::DbPools;
use marquee_db::entities::{
    activity_history, anime_id_mappings, collections, episodes, media_aliases, media_external_ids,
    media_file_episodes, media_files, media_items, root_folders, series_details, version_targets,
};
use marquee_domain::hygiene::HygienePolicy;
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::{
    ActivityEventType, ActivityHistoryId, DownloadProtocol, EpisodeId, LibraryId, MediaFileId,
    MediaItemId, TrackedDownloadId, VersionTargetId,
};
use marquee_integrations::mediainfo::MediaInfoProber;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Semaphore;

use crate::config_store::ConfigStore;
use crate::error::CoreError;
use crate::events::EventBus;
use crate::media_fs::{
    RecycleBinCleanupSummary, TransferOutcome,
    load_hygiene_policy, load_media_management_config, save_hygiene_policy,
    save_media_management_config_with_data_dir,
};
use crate::quality::QualityService;
use crate::routing::RoutingService;
use crate::targets::MediaFileView;

pub use self::cross_seed::CrossSeedOutboxHandler;
pub use self::jobs::{
    OrganizeApplyBulkJobHandler, OrganizeApplyJobHandler, RecycleBinCleanupJobHandler,
};
pub use self::scan::ManualImportCandidateView;
use self::naming::clean_opt_len;

pub const JOB_RECYCLE_BIN_CLEANUP: &str = "recycle_bin_cleanup";
pub const JOB_ORGANIZE_APPLY: &str = "organize_apply";
pub const JOB_ORGANIZE_APPLY_BULK: &str = "organize_apply_bulk";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ImportMode {
    #[default]
    Auto,
    HardlinkOrCopy,
    Copy,
    Move,
}

#[derive(Debug, Clone)]
pub struct ImportFileRequest {
    pub source_path: PathBuf,
    pub version_target_id: VersionTargetId,
    pub episode_ids: Vec<EpisodeId>,
    pub mode: ImportMode,
    pub replace_existing: bool,
    pub tracked_download_id: Option<TrackedDownloadId>,
    pub source_title: Option<String>,
    pub protocol: Option<DownloadProtocol>,
    pub indexer_name: Option<String>,
    pub download_client_name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportFileResult {
    pub media_file: MediaFileView,
    pub destination_path: PathBuf,
    pub relative_path: String,
    pub transfer_outcome: TransferOutcome,
    pub is_upgrade: bool,
    pub replaced_files: Vec<String>,
    pub recycled_paths: Vec<PathBuf>,
    pub extra_files_imported: Vec<String>,
    pub activity_history_id: ActivityHistoryId,
}

#[derive(Debug, Clone, Serialize)]
pub struct OrganizePreviewItem {
    pub media_file_id: MediaFileId,
    pub current_relative_path: String,
    pub proposed_relative_path: String,
    pub changed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct OrganizeApplyReport {
    pub target_id: VersionTargetId,
    pub renamed_count: usize,
    pub skipped_count: usize,
    pub items: Vec<OrganizePreviewItem>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BulkOrganizePreviewQuery {
    pub library_id: Option<LibraryId>,
    pub target_ids: Option<Vec<VersionTargetId>>,
    pub search: Option<String>,
    pub only_changed: bool,
    pub page: u64,
    pub page_size: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct BulkOrganizeTargetPreview {
    pub version_target_id: VersionTargetId,
    pub media_item_id: MediaItemId,
    pub library_id: LibraryId,
    pub media_type: String,
    pub title: String,
    pub year: Option<i32>,
    pub label: String,
    pub total_files: usize,
    pub changed_files: usize,
    pub items: Vec<OrganizePreviewItem>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BulkOrganizePreviewResponse {
    pub total_targets_scanned: usize,
    pub targets_needing_rename: usize,
    pub files_to_rename: usize,
    pub clean_targets: usize,
    pub total: usize,
    pub page: u64,
    pub page_size: u64,
    pub has_more: bool,
    pub items: Vec<BulkOrganizeTargetPreview>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BulkOrganizeApplyRequest {
    pub library_id: Option<LibraryId>,
    pub target_ids: Option<Vec<VersionTargetId>>,
    #[serde(default)]
    pub exclude_target_ids: Vec<VersionTargetId>,
    pub search: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkOrganizeTargetFailure {
    pub version_target_id: VersionTargetId,
    pub title: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkOrganizeApplyReport {
    pub total_targets: usize,
    pub processed_targets: usize,
    pub renamed_targets: usize,
    pub renamed_files: usize,
    pub skipped_files: usize,
    pub failed_targets: usize,
    pub cancelled: bool,
    pub failures: Vec<BulkOrganizeTargetFailure>,
}

pub(super) struct TargetImportContext {
    pub(super) target: version_targets::Model,
    pub(super) root_folder: root_folders::Model,
    pub(super) media_item: media_items::Model,
    pub(super) series_detail: Option<series_details::Model>,
    pub(super) is_anime_content: bool,
    pub(super) collection_name: Option<String>,
    pub(super) original_title: Option<String>,
    pub(super) external_ids: Vec<media_external_ids::Model>,
    pub(super) item_episodes: Vec<episodes::Model>,
    pub(super) existing_files: Vec<media_files::Model>,
    pub(super) file_ep_map: HashMap<i64, Vec<i64>>,
    pub(super) sibling_target_count: u64,
}

fn pick_original_title(
    item: &media_items::Model,
    aliases: &[media_aliases::Model],
) -> Option<String> {
    let orig_lang = item
        .original_language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    aliases
        .iter()
        .find(|a| {
            a.source == "tmdb"
                && a.language
                    .as_deref()
                    .is_some_and(|l| l.eq_ignore_ascii_case(orig_lang))
                && !a.alias.trim().is_empty()
                && !a.alias.trim().eq_ignore_ascii_case(&item.title)
        })
        .map(|a| a.alias.trim().to_string())
}

use crate::hooks::{FileLifecycleHook, TargetLifecycleHook};

#[derive(Clone)]
pub struct ImportService {
    pub(super) db: DbPools,
    pub(super) config_store: ConfigStore,
    pub(super) quality: QualityService,
    pub(super) events: EventBus,
    pub(super) prober: MediaInfoProber,
    pub(super) routing: Option<RoutingService>,
    pub(super) artwork: Option<crate::artwork::ArtworkService>,
    pub(super) data_dir: Option<PathBuf>,
    pub(super) target_locks: Arc<crate::targets::TargetLockRegistry>,
    pub(super) target_hooks: Vec<Arc<dyn TargetLifecycleHook>>,
    pub(super) file_hooks: Vec<Arc<dyn FileLifecycleHook>>,
}

impl ImportService {
    pub fn new(
        db: DbPools,
        config_store: ConfigStore,
        quality: QualityService,
        events: EventBus,
        ffprobe_semaphore: Arc<Semaphore>,
    ) -> Self {
        Self {
            db,
            config_store,
            quality,
            events,
            prober: MediaInfoProber::with_semaphore(ffprobe_semaphore),
            routing: None,
            artwork: None,
            data_dir: None,
            target_locks: Arc::new(crate::targets::TargetLockRegistry::new()),
            target_hooks: Vec::new(),
            file_hooks: Vec::new(),
        }
    }

    pub fn with_routing(mut self, routing: RoutingService) -> Self {
        self.routing = Some(routing);
        self
    }

    pub fn with_artwork(mut self, artwork: crate::artwork::ArtworkService) -> Self {
        self.artwork = Some(artwork);
        self
    }

    pub fn with_data_dir(mut self, data_dir: PathBuf) -> Self {
        self.data_dir = Some(data_dir);
        self
    }

    pub fn with_target_locks(
        mut self,
        target_locks: Arc<crate::targets::TargetLockRegistry>,
    ) -> Self {
        self.target_locks = target_locks;
        self
    }

    pub fn with_target_hook(mut self, hook: Arc<dyn TargetLifecycleHook>) -> Self {
        self.target_hooks.push(hook);
        self
    }

    pub fn with_file_hook(mut self, hook: Arc<dyn FileLifecycleHook>) -> Self {
        self.file_hooks.push(hook);
        self
    }

    pub async fn get_media_management_config(&self) -> Result<MediaManagementConfig, CoreError> {
        load_media_management_config(&self.config_store).await
    }

    pub async fn update_media_management_config(
        &self,
        cfg: MediaManagementConfig,
    ) -> Result<MediaManagementConfig, CoreError> {
        if let Some(ref bin_raw) = cfg.recycle_bin_path
            && !bin_raw.trim().is_empty()
        {
            let bin_path = Path::new(bin_raw.trim());
            let all_roots = root_folders::Entity::find()
                .all(self.db.read().conn())
                .await?;
            for rf in &all_roots {
                crate::media_fs::ensure_recycle_bin_disjoint_from_root_async(
                    bin_path,
                    Path::new(&rf.path),
                    "recycle_bin_path",
                )
                .await?;
            }
        }
        save_media_management_config_with_data_dir(
            &self.config_store,
            cfg,
            self.data_dir.as_deref(),
        )
        .await
    }

    pub async fn get_hygiene_policy(&self) -> Result<HygienePolicy, CoreError> {
        load_hygiene_policy(&self.config_store).await
    }

    pub async fn update_hygiene_policy(
        &self,
        policy: HygienePolicy,
    ) -> Result<HygienePolicy, CoreError> {
        save_hygiene_policy(&self.config_store, policy).await
    }

    pub async fn cleanup_recycle_bin(&self) -> Result<RecycleBinCleanupSummary, CoreError> {
        self.cleanup_recycle_bin_with_cancel(None).await
    }

    pub async fn cleanup_recycle_bin_with_cancel(
        &self,
        cancel: Option<tokio_util::sync::CancellationToken>,
    ) -> Result<RecycleBinCleanupSummary, CoreError> {
        let cfg = load_media_management_config(&self.config_store).await?;
        if cfg.read_only_mode {
            return Err(CoreError::Forbidden(
                "Read-Only Safe Mode is enabled; recycle bin cleanup is blocked".to_string(),
            ));
        }
        let Some(bin_path) = cfg.recycle_bin_path else {
            return Ok(RecycleBinCleanupSummary::default());
        };
        let path_buf = PathBuf::from(&bin_path);
        let all_roots = root_folders::Entity::find()
            .all(self.db.read().conn())
            .await?;
        for rf in &all_roots {
            crate::media_fs::ensure_recycle_bin_disjoint_from_root_async(
                &path_buf,
                Path::new(&rf.path),
                "recycle_bin_path",
            )
            .await?;
        }
        let cleanup_days = cfg.recycle_bin_cleanup_days;
        let data_dir = self.data_dir.clone();
        tokio::task::spawn_blocking(move || {
            crate::media_fs::cleanup_expired_recycle_bin_with_cancel(
                &path_buf,
                cleanup_days,
                data_dir.as_deref(),
                cancel.as_ref(),
            )
        })
        .await
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("Recycle bin cleanup task panicked: {e}"))
        })?
    }

    pub(super) async fn load_target_context(
        &self,
        target_id: VersionTargetId,
    ) -> Result<TargetImportContext, CoreError> {
        let conn = self.db.read().conn();
        let target = version_targets::Entity::find_by_id(target_id.as_i64())
            .one(conn)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Version target {} not found", target_id.as_i64()))
            })?;
        let root_folder = root_folders::Entity::find_by_id(target.root_folder_id)
            .one(conn)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Root folder {} not found", target.root_folder_id))
            })?;
        let media_item = media_items::Entity::find_by_id(target.media_item_id)
            .one(conn)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Media item {} not found", target.media_item_id))
            })?;
        let series_detail = if media_item.media_type != "movie" {
            series_details::Entity::find_by_id(media_item.id)
                .one(conn)
                .await?
        } else {
            None
        };
        let collection_name = if let Some(cid) = media_item.collection_id {
            collections::Entity::find_by_id(cid)
                .one(conn)
                .await?
                .map(|c| c.title)
        } else {
            None
        };
        let original_title = if media_item
            .original_language
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            let tmdb_aliases = media_aliases::Entity::find()
                .filter(media_aliases::Column::MediaItemId.eq(media_item.id))
                .filter(media_aliases::Column::Source.eq("tmdb"))
                .filter(media_aliases::Column::Language.is_not_null())
                .order_by_asc(media_aliases::Column::Id)
                .all(conn)
                .await?;
            pick_original_title(&media_item, &tmdb_aliases)
        } else {
            None
        };
        let external_ids = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::MediaItemId.eq(media_item.id))
            .all(conn)
            .await?;
        let item_episodes = if media_item.media_type != "movie" {
            episodes::Entity::find()
                .filter(episodes::Column::MediaItemId.eq(media_item.id))
                .order_by_asc(episodes::Column::SeasonNumber)
                .order_by_asc(episodes::Column::EpisodeNumber)
                .all(conn)
                .await?
        } else {
            Vec::new()
        };
        let existing_files = media_files::Entity::find()
            .filter(media_files::Column::VersionTargetId.eq(target.id))
            .order_by_asc(media_files::Column::Id)
            .all(conn)
            .await?;
        let mut file_ep_map: HashMap<i64, Vec<i64>> = HashMap::new();
        if !existing_files.is_empty() {
            let fids: Vec<i64> = existing_files.iter().map(|f| f.id).collect();
            for chunk in fids.chunks(250) {
                let joins = media_file_episodes::Entity::find()
                    .filter(media_file_episodes::Column::MediaFileId.is_in(chunk.to_vec()))
                    .all(conn)
                    .await?;
                for j in joins {
                    file_ep_map
                        .entry(j.media_file_id)
                        .or_default()
                        .push(j.episode_id);
                }
            }
        }
        let sibling_target_count = version_targets::Entity::find()
            .filter(version_targets::Column::MediaItemId.eq(media_item.id))
            .count(conn)
            .await?;
        let is_anime_content = marquee_db::rollups::is_item_anime_content_conn(
            conn,
            media_item.id,
            &media_item.media_type,
        )
        .await?;

        Ok(TargetImportContext {
            target,
            root_folder,
            media_item,
            series_detail,
            is_anime_content,
            collection_name,
            original_title,
            external_ids,
            item_episodes,
            existing_files,
            file_ep_map,
            sibling_target_count,
        })
    }

    /// Batch-load `TargetImportContext` rows for up to a few hundred target IDs using
    /// constant-count `IN (...)` queries against `ReadDb`, preserving the caller's order.
    pub(super) async fn load_target_contexts_batch(
        &self,
        target_ids: &[i64],
    ) -> Result<Vec<TargetImportContext>, CoreError> {
        if target_ids.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.db.read().conn();

        let targets = version_targets::Entity::find()
            .filter(version_targets::Column::Id.is_in(target_ids.to_vec()))
            .all(conn)
            .await?;
        if targets.is_empty() {
            return Ok(Vec::new());
        }

        let mut target_map: HashMap<i64, version_targets::Model> =
            targets.into_iter().map(|t| (t.id, t)).collect();
        let ordered_targets: Vec<version_targets::Model> = target_ids
            .iter()
            .filter_map(|id| target_map.remove(id))
            .collect();

        let mut root_ids: Vec<i64> = ordered_targets.iter().map(|t| t.root_folder_id).collect();
        root_ids.sort_unstable();
        root_ids.dedup();
        let root_map: HashMap<i64, root_folders::Model> = root_folders::Entity::find()
            .filter(root_folders::Column::Id.is_in(root_ids))
            .all(conn)
            .await?
            .into_iter()
            .map(|r| (r.id, r))
            .collect();

        let mut media_ids: Vec<i64> = ordered_targets.iter().map(|t| t.media_item_id).collect();
        media_ids.sort_unstable();
        media_ids.dedup();
        let media_map: HashMap<i64, media_items::Model> = media_items::Entity::find()
            .filter(media_items::Column::Id.is_in(media_ids.clone()))
            .all(conn)
            .await?
            .into_iter()
            .map(|m| (m.id, m))
            .collect();

        let mut collection_ids: Vec<i64> = media_map
            .values()
            .filter_map(|m| m.collection_id)
            .collect();
        collection_ids.sort_unstable();
        collection_ids.dedup();
        let collection_name_map: HashMap<i64, String> = if collection_ids.is_empty() {
            HashMap::new()
        } else {
            collections::Entity::find()
                .filter(collections::Column::Id.is_in(collection_ids))
                .all(conn)
                .await?
                .into_iter()
                .map(|c| (c.id, c.title))
                .collect()
        };

        let non_movie_ids: Vec<i64> = media_map
            .values()
            .filter(|m| m.media_type != "movie")
            .map(|m| m.id)
            .collect();

        let series_map: HashMap<i64, series_details::Model> = if non_movie_ids.is_empty() {
            HashMap::new()
        } else {
            series_details::Entity::find()
                .filter(series_details::Column::MediaItemId.is_in(non_movie_ids.clone()))
                .all(conn)
                .await?
                .into_iter()
                .map(|sd| (sd.media_item_id, sd))
                .collect()
        };

        let mut alias_map: HashMap<i64, Vec<media_aliases::Model>> = HashMap::new();
        for alias in media_aliases::Entity::find()
            .filter(media_aliases::Column::MediaItemId.is_in(media_ids.clone()))
            .filter(media_aliases::Column::Source.eq("tmdb"))
            .filter(media_aliases::Column::Language.is_not_null())
            .order_by_asc(media_aliases::Column::Id)
            .all(conn)
            .await?
        {
            alias_map.entry(alias.media_item_id).or_default().push(alias);
        }

        let mut ext_map: HashMap<i64, Vec<media_external_ids::Model>> = HashMap::new();
        for ext in media_external_ids::Entity::find()
            .filter(media_external_ids::Column::MediaItemId.is_in(media_ids.clone()))
            .all(conn)
            .await?
        {
            ext_map.entry(ext.media_item_id).or_default().push(ext);
        }

        let mut candidate_tmdb_ids: Vec<i32> = Vec::new();
        let mut candidate_tvdb_ids: Vec<i32> = Vec::new();
        for item in media_map.values() {
            if item.media_type.eq_ignore_ascii_case("anime") {
                continue;
            }
            if series_map
                .get(&item.id)
                .is_some_and(|sd| sd.series_type.eq_ignore_ascii_case("anime"))
            {
                continue;
            }
            if let Some(exts) = ext_map.get(&item.id) {
                if exts
                    .iter()
                    .any(|r| r.provider.eq_ignore_ascii_case("anilist"))
                {
                    continue;
                }
                for r in exts {
                    if (r.provider.eq_ignore_ascii_case("tmdb_movie")
                        || r.provider.eq_ignore_ascii_case("tmdb_tv"))
                        && let Ok(id) = r.external_id.trim().parse::<i32>()
                        && id > 0
                    {
                        candidate_tmdb_ids.push(id);
                    } else if r.provider.eq_ignore_ascii_case("tvdb")
                        && let Ok(id) = r.external_id.trim().parse::<i32>()
                        && id > 0
                    {
                        candidate_tvdb_ids.push(id);
                    }
                }
            }
        }
        candidate_tmdb_ids.sort_unstable();
        candidate_tmdb_ids.dedup();
        candidate_tvdb_ids.sort_unstable();
        candidate_tvdb_ids.dedup();
        let anime_mappings = if candidate_tmdb_ids.is_empty() && candidate_tvdb_ids.is_empty() {
            Vec::new()
        } else {
            let mut cond = sea_orm::Condition::any();
            if !candidate_tmdb_ids.is_empty() {
                cond = cond.add(anime_id_mappings::Column::TmdbId.is_in(candidate_tmdb_ids));
            }
            if !candidate_tvdb_ids.is_empty() {
                cond = cond.add(anime_id_mappings::Column::TvdbId.is_in(candidate_tvdb_ids));
            }
            anime_id_mappings::Entity::find()
                .filter(cond)
                .all(conn)
                .await?
        };

        let mut eps_map: HashMap<i64, Vec<episodes::Model>> = HashMap::new();
        if !non_movie_ids.is_empty() {
            for ep in episodes::Entity::find()
                .filter(episodes::Column::MediaItemId.is_in(non_movie_ids))
                .order_by_asc(episodes::Column::SeasonNumber)
                .order_by_asc(episodes::Column::EpisodeNumber)
                .all(conn)
                .await?
            {
                eps_map.entry(ep.media_item_id).or_default().push(ep);
            }
        }

        let present_target_ids: Vec<i64> = ordered_targets.iter().map(|t| t.id).collect();
        let all_files = media_files::Entity::find()
            .filter(media_files::Column::VersionTargetId.is_in(present_target_ids))
            .order_by_asc(media_files::Column::Id)
            .all(conn)
            .await?;

        let mut files_by_target: HashMap<i64, Vec<media_files::Model>> = HashMap::new();
        let mut all_file_ids: Vec<i64> = Vec::with_capacity(all_files.len());
        for f in all_files {
            all_file_ids.push(f.id);
            files_by_target
                .entry(f.version_target_id)
                .or_default()
                .push(f);
        }

        let mut all_file_ep_map: HashMap<i64, Vec<i64>> = HashMap::new();
        for chunk in all_file_ids.chunks(250) {
            let joins = media_file_episodes::Entity::find()
                .filter(media_file_episodes::Column::MediaFileId.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for j in joins {
                all_file_ep_map
                    .entry(j.media_file_id)
                    .or_default()
                    .push(j.episode_id);
            }
        }

        let mut sibling_counts: HashMap<i64, u64> = HashMap::new();
        for row in version_targets::Entity::find()
            .filter(version_targets::Column::MediaItemId.is_in(media_ids))
            .all(conn)
            .await?
        {
            *sibling_counts.entry(row.media_item_id).or_insert(0) += 1;
        }

        let mut out = Vec::with_capacity(ordered_targets.len());
        for target in ordered_targets {
            let Some(root_folder) = root_map.get(&target.root_folder_id).cloned() else {
                continue;
            };
            let Some(media_item) = media_map.get(&target.media_item_id).cloned() else {
                continue;
            };
            let existing_files = files_by_target.remove(&target.id).unwrap_or_default();
            let mut file_ep_map: HashMap<i64, Vec<i64>> = HashMap::new();
            for f in &existing_files {
                if let Some(ep_ids) = all_file_ep_map.remove(&f.id) {
                    file_ep_map.insert(f.id, ep_ids);
                }
            }
            let media_id = media_item.id;
            let series_detail = series_map.get(&media_id).cloned();
            let collection_name = media_item
                .collection_id
                .and_then(|cid| collection_name_map.get(&cid).cloned());
            let original_title = pick_original_title(
                &media_item,
                alias_map.get(&media_id).map_or(&[], Vec::as_slice),
            );
            let external_ids = ext_map.get(&media_id).cloned().unwrap_or_default();
            let is_anime_content = media_item.media_type.eq_ignore_ascii_case("anime")
                || series_detail
                    .as_ref()
                    .is_some_and(|sd| sd.series_type.eq_ignore_ascii_case("anime"))
                || external_ids
                    .iter()
                    .any(|r| r.provider.eq_ignore_ascii_case("anilist"))
                || {
                    let is_movie = media_item.media_type == "movie";
                    let pref_tmdb = if is_movie { "tmdb_movie" } else { "tmdb_tv" };
                    let fb_tmdb = if is_movie { "tmdb_tv" } else { "tmdb_movie" };
                    let tmdb_id = external_ids
                        .iter()
                        .find(|r| r.provider.eq_ignore_ascii_case(pref_tmdb))
                        .or_else(|| {
                            external_ids
                                .iter()
                                .find(|r| r.provider.eq_ignore_ascii_case(fb_tmdb))
                        })
                        .and_then(|r| r.external_id.trim().parse::<i32>().ok())
                        .filter(|&id| id > 0);
                    let tvdb_id = external_ids
                        .iter()
                        .find(|r| r.provider.eq_ignore_ascii_case("tvdb"))
                        .and_then(|r| r.external_id.trim().parse::<i32>().ok())
                        .filter(|&id| id > 0);
                    anime_mappings.iter().any(|m| {
                        (m.media_type == "movie") == is_movie
                            && ((tmdb_id.is_some() && m.tmdb_id == tmdb_id)
                                || (tvdb_id.is_some() && m.tvdb_id == tvdb_id))
                    })
                };
            let item_episodes = eps_map.get(&media_id).cloned().unwrap_or_default();
            let sibling_target_count = sibling_counts.get(&media_id).copied().unwrap_or(1);

            out.push(TargetImportContext {
                target,
                root_folder,
                media_item,
                series_detail,
                is_anime_content,
                collection_name,
                original_title,
                external_ids,
                item_episodes,
                existing_files,
                file_ep_map,
                sibling_target_count,
            });
        }

        Ok(out)
    }

    pub(super) async fn record_import_failed(
        &self,
        ctx: &TargetImportContext,
        req: &ImportFileRequest,
        source_title: &str,
        reason: &str,
        offending_file: &str,
    ) {
        let now = Utc::now().fixed_offset();
        let target_id = ctx.target.id;
        let media_item_id = ctx.media_item.id;
        let tracked_download_id = req.tracked_download_id.map(TrackedDownloadId::as_i64);
        let source_title: String = source_title.trim().chars().take(512).collect();
        let protocol = req.protocol.map(|p| p.as_str().to_string());
        let indexer_name = clean_opt_len(req.indexer_name.clone(), 128);
        let client_name = clean_opt_len(req.download_client_name.clone(), 128);
        let details_json = json!({
            "reason": reason,
            "offending_file": offending_file,
        })
        .to_string();

        let _ = self
            .db
            .write_tx_retry(|tx| {
                let source_title = source_title.clone();
                let protocol = protocol.clone();
                let indexer_name = indexer_name.clone();
                let client_name = client_name.clone();
                let details_json = details_json.clone();
                Box::pin(async move {
                    let ep_ids = if let Some(td_id) = tracked_download_id {
                        crate::acquisition::history::episodes::load_tracked_download_episode_ids_tx(
                            tx, td_id,
                        )
                        .await
                        .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    let hist = activity_history::ActiveModel {
                        event_type: Set(ActivityEventType::ImportFailed.as_str().to_string()),
                        media_item_id: Set(Some(media_item_id)),
                        version_target_id: Set(Some(target_id)),
                        episode_id: Set(ep_ids.first().copied()),
                        tracked_download_id: Set(tracked_download_id),
                        source_title: Set(source_title),
                        quality: Set(None),
                        custom_format_score: Set(None),
                        protocol: Set(protocol),
                        indexer_name: Set(indexer_name),
                        download_client_name: Set(client_name),
                        details_json: Set(details_json),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    crate::acquisition::history::episodes::record_activity_history_episodes_tx(
                        tx, hist.id, &ep_ids,
                    )
                    .await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await
            .inspect_err(|err| {
                tracing::warn!(
                    target_id,
                    media_item_id,
                    error = %err,
                    "Failed recording import_failed activity history event"
                );
            });
    }
}
