//! Full-library disk scan orchestration and candidate discovery coordination.
//!
//! Owns `scan_library_with_progress`, `LibraryScanContext`, and owned-directory resolution.
//! Delegates mount/mass-prune guards to `scanner::fs_guard`, metadata upsert/rematch to
//! `scanner::metadata_upsert`, target indexing to `scanner::scan_indexing`, and title scoring
//! to `scanner::tmdb_match`.
//! Invariant: never holds DB write transactions across filesystem walking, `ffprobe`, or TMDB HTTP calls.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Instant;

use marquee_db::entities::{
    import_exclusions, libraries, library_default_tags, root_folders, version_targets,
};
use marquee_domain::quality::{CompiledRuleset, QualityProfile};
use marquee_domain::{
    EpisodeOrdering, LibraryId, MediaType, MinimumAvailability, MonitorPreset, QualityProfileId,
    RootFolderId, ScanLabelMode, ScanProfileMode, TagId, VersionTargetId,
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use tokio_util::sync::CancellationToken;

use crate::error::CoreError;
use crate::jobs::JobContext;
use crate::media_fs::{load_media_management_config, resolve_target_dir};

use super::discovery::{discover_unmatched_files, group_discovered_candidates};
use super::fs_guard::check_roots_empty;
use super::jobs::report_scan_progress;
use super::scan_indexing::{merge_target_scan_report, parse_candidate_hints};
use super::types::{DiscoveredCandidate, LibraryScanReport, ScanOptions, ScanSessionCache};
use super::{MAX_UNMATCHED_FILES, ScannerService};

pub(super) struct BestMatchContext {
    pub(super) simple_profiles: Vec<QualityProfile>,
    pub(super) ruleset: Arc<CompiledRuleset>,
    pub(super) bad_groups: Vec<String>,
}

pub(super) struct LibraryScanContext {
    pub(super) library: libraries::Model,
    pub(super) root_folders: Vec<root_folders::Model>,
    pub(super) targets: Vec<version_targets::Model>,
    pub(super) excluded_tmdb_ids: HashSet<i32>,
    pub(super) excluded_tvdb_ids: HashSet<i32>,
    pub(super) media_type: MediaType,
    pub(super) scan_label_mode: ScanLabelMode,
    pub(super) default_monitor_preset: MonitorPreset,
    pub(super) default_min_avail: MinimumAvailability,
    pub(super) default_episode_ordering: EpisodeOrdering,
    pub(super) scan_profile_mode: ScanProfileMode,
    pub(super) resolved_scan_profile_id: Option<QualityProfileId>,
    pub(super) default_tag_ids: Vec<TagId>,
    pub(super) profile_default_labels: HashMap<i64, String>,
    pub(super) best_match_ctx: Option<BestMatchContext>,
}

pub(super) struct CandidateHints {
    pub(super) leaf_name: String,
    pub(super) fallback_title: String,
    pub(super) fallback_year: Option<i32>,
    pub(super) embedded_tmdb_id: Option<i32>,
    pub(super) embedded_tvdb_id: Option<i32>,
    pub(super) effective_edition: Option<String>,
    pub(super) effective_resolution: Option<String>,
}

impl ScannerService {
    pub async fn scan_library(
        &self,
        library_id: LibraryId,
        opts: ScanOptions,
        cancel: CancellationToken,
    ) -> Result<LibraryScanReport, CoreError> {
        self.scan_library_with_progress(library_id, opts, cancel, None)
            .await
    }

    /// Walks all root folders of `library_id`, discovers new media candidates via TMDB matching,
    /// scans existing targets, and prunes missing files (guarded by unmounted-NAS and mass-prune
    /// circuit breakers). Respects `cancel` and never holds DB write TXs across disk or HTTP I/O.
    pub async fn scan_library_with_progress(
        &self,
        library_id: LibraryId,
        opts: ScanOptions,
        cancel: CancellationToken,
        progress: Option<&JobContext>,
    ) -> Result<LibraryScanReport, CoreError> {
        self.scan_library_with_slice(library_id, opts, cancel, progress, None)
            .await
    }

    pub(super) async fn scan_library_with_slice(
        &self,
        library_id: LibraryId,
        opts: ScanOptions,
        cancel: CancellationToken,
        progress: Option<&JobContext>,
        progress_slice: Option<(i32, i32, i32)>,
    ) -> Result<LibraryScanReport, CoreError> {
        let scan_started = Instant::now();
        let ctx = self.load_library_scan_context(library_id).await?;
        let cfg = load_media_management_config(&self.config_store).await?;
        let tmdb_client = self.settings.tmdb_client().await.ok();
        let tvdb_client = if ctx.media_type != MediaType::Movie {
            self.settings.tvdb_client().await.ok()
        } else {
            None
        };

        let ffprobe_ok = if cfg.use_ffprobe {
            self.prober.is_available().await
        } else {
            false
        };
        let ruleset = if let Some(ref bmc) = ctx.best_match_ctx {
            Arc::clone(&bmc.ruleset)
        } else {
            self.quality.compiled_ruleset().await?
        };
        let bad_groups = if let Some(ref bmc) = ctx.best_match_ctx {
            bmc.bad_groups.clone()
        } else {
            self.quality.active_bad_groups().await
        };
        let mut distinct_profile_ids: HashSet<i64> = ctx
            .targets
            .iter()
            .filter_map(|t| t.quality_profile_id)
            .collect();
        if let Some(pid) = ctx.resolved_scan_profile_id {
            distinct_profile_ids.insert(pid.as_i64());
        }
        let mut profiles_by_id = HashMap::with_capacity(distinct_profile_ids.len());
        for pid in distinct_profile_ids {
            if let Ok(prof) = self
                .quality
                .get_effective_domain_profile(QualityProfileId::new(pid))
                .await
            {
                profiles_by_id.insert(pid, prof);
            }
        }
        let recycle_bin = cfg.recycle_bin_path.as_deref().map(PathBuf::from);
        let root_is_empty = check_roots_empty(
            ctx.root_folders
                .iter()
                .map(|rf| (rf.id, PathBuf::from(&rf.path)))
                .collect(),
            recycle_bin.clone(),
        )
        .await?;
        let session = ScanSessionCache {
            cfg,
            ffprobe_ok,
            ruleset,
            bad_groups,
            profiles_by_id,
            root_is_empty,
        };

        let mut report = LibraryScanReport {
            library_id: LibraryId::new(ctx.library.id),
            targets_scanned: 0,
            items_discovered: 0,
            tmdb_matched: 0,
            files_scanned: 0,
            files_added: 0,
            files_updated: 0,
            files_unchanged: 0,
            files_probed: 0,
            files_pruned: 0,
            unmatched_files: Vec::new(),
            warnings: Vec::new(),
        };

        let (all_root_folders, all_target_folders) = {
            let conn = self.db.read().conn();
            let rfs: Vec<(i64, String)> = root_folders::Entity::find()
                .select_only()
                .column(root_folders::Column::Id)
                .column(root_folders::Column::Path)
                .into_tuple()
                .all(conn)
                .await?;
            let targets: Vec<(i64, String)> = version_targets::Entity::find()
                .select_only()
                .column(version_targets::Column::RootFolderId)
                .column(version_targets::Column::FolderPath)
                .into_tuple()
                .all(conn)
                .await?;
            (rfs, targets)
        };
        let (owned_dirs, owned_standalone_parents) =
            resolve_owned_target_dirs(&all_root_folders, &all_target_folders).await?;
        let discovered_candidates = discover_library_candidates(
            &ctx,
            owned_dirs,
            &owned_standalone_parents,
            recycle_bin,
            &cancel,
            &mut report,
        )
        .await?;

        let total_work = ctx.targets.len() + discovered_candidates.len();
        let total_i32 = i32::try_from(total_work.max(1)).unwrap_or(i32::MAX);
        let mut processed: usize = 0;

        tracing::info!(
            library_id = ctx.library.id,
            library = %ctx.library.name,
            media_type = %ctx.library.media_type,
            root_folders = ctx.root_folders.len(),
            existing_targets = ctx.targets.len(),
            new_candidates = discovered_candidates.len(),
            tmdb_configured = tmdb_client.is_some(),
            tvdb_configured = tvdb_client.is_some(),
            "starting library scan"
        );

        report_scan_progress(
            progress,
            progress_slice,
            0,
            total_i32,
            Some(format!(
                "Scanning '{}' ({} item(s))",
                ctx.library.name, total_work
            )),
        )
        .await;

        // 1. Rescan existing targets (retrying TMDB match for any unmatched items when TMDB is configured).
        let mut prune_disabled_roots = if opts.prune_missing && !ctx.targets.is_empty() {
            self.probe_mass_prune_circuit_breaker(&ctx, &mut report)
                .await?
        } else {
            HashSet::new()
        };
        let matched_items =
            if (tmdb_client.is_some() || tvdb_client.is_some()) && !ctx.targets.is_empty() {
                self.load_matched_item_ids(&ctx.targets, ctx.media_type)
                    .await?
            } else {
                HashSet::new()
            };
        let mut attempted_rematch_items: HashSet<i64> = HashSet::new();

        for target in &ctx.targets {
            if cancel.is_cancelled() {
                tracing::info!(
                    library_id = ctx.library.id,
                    library = %ctx.library.name,
                    "library scan cancelled"
                );
                return Err(CoreError::BadRequest("Library scan cancelled".to_string()));
            }
            let cur = i32::try_from(processed).unwrap_or(i32::MAX);
            report_scan_progress(
                progress,
                progress_slice,
                cur,
                total_i32,
                Some(format!(
                    "Scanning '{}': {}",
                    ctx.library.name, target.folder_path
                )),
            )
            .await;
            if tmdb_client.is_some() || tvdb_client.is_some() {
                self.maybe_rematch_existing_target(
                    target,
                    ctx.media_type,
                    tmdb_client.as_ref(),
                    tvdb_client.as_ref(),
                    &ctx.excluded_tmdb_ids,
                    &ctx.excluded_tvdb_ids,
                    &matched_items,
                    &mut attempted_rematch_items,
                    &cancel,
                    &mut report,
                )
                .await;
            }
            let target_opts = if prune_disabled_roots.contains(&target.root_folder_id) {
                ScanOptions {
                    prune_missing: false,
                    ..opts
                }
            } else {
                opts
            };
            match self
                .scan_target_inner(
                    VersionTargetId::new(target.id),
                    target_opts,
                    cancel.clone(),
                    Some(&session),
                )
                .await
            {
                Ok((target_report, target_warnings, root_appeared_empty)) => {
                    if root_appeared_empty {
                        prune_disabled_roots.insert(target.root_folder_id);
                    }
                    merge_target_scan_report(&mut report, target_report);
                    report.warnings.extend(target_warnings);
                }
                Err(err) => {
                    if cancel.is_cancelled() {
                        return Err(err);
                    }
                    tracing::warn!(
                        library_id = ctx.library.id,
                        target_id = target.id,
                        folder = %target.folder_path,
                        error = %err,
                        "target scan failed"
                    );
                    report.warnings.push(format!(
                        "Target {} ('{}') scan failed: {err}",
                        target.id, target.label
                    ));
                }
            }
            processed += 1;
        }

        // 2. Index newly discovered folders / standalone movie files.
        for candidate in discovered_candidates {
            if cancel.is_cancelled() {
                tracing::info!(
                    library_id = ctx.library.id,
                    library = %ctx.library.name,
                    "library scan cancelled"
                );
                return Err(CoreError::BadRequest("Library scan cancelled".to_string()));
            }

            let hints = parse_candidate_hints(&candidate);
            let cur = i32::try_from(processed).unwrap_or(i32::MAX);
            report_scan_progress(
                progress,
                progress_slice,
                cur,
                total_i32,
                Some(format!(
                    "Scanning '{}': {}",
                    ctx.library.name, hints.fallback_title
                )),
            )
            .await;

            self.index_discovered_candidate(
                &ctx,
                &session,
                candidate,
                hints,
                tmdb_client.as_ref(),
                tvdb_client.as_ref(),
                opts,
                &cancel,
                &mut report,
            )
            .await?;

            processed += 1;
        }

        report_scan_progress(
            progress,
            progress_slice,
            total_i32,
            total_i32,
            Some(format!(
                "Scanned '{}' ({} discovered, {} file(s) added, {} unchanged)",
                ctx.library.name,
                report.items_discovered,
                report.files_added,
                report.files_unchanged
            )),
        )
        .await;

        tracing::info!(
            library_id = ctx.library.id,
            library = %ctx.library.name,
            targets_scanned = report.targets_scanned,
            items_discovered = report.items_discovered,
            tmdb_matched = report.tmdb_matched,
            files_scanned = report.files_scanned,
            files_added = report.files_added,
            files_updated = report.files_updated,
            files_unchanged = report.files_unchanged,
            files_pruned = report.files_pruned,
            unmatched_files = report.unmatched_files.len(),
            warnings = report.warnings.len(),
            duration_ms = scan_started.elapsed().as_millis() as u64,
            "completed library scan"
        );

        Ok(report)
    }

    async fn load_library_scan_context(
        &self,
        library_id: LibraryId,
    ) -> Result<LibraryScanContext, CoreError> {
        let (library, root_folders, targets, excluded_tmdb_ids, excluded_tvdb_ids, default_tag_ids) = {
            let conn = self.db.read().conn();
            let library = libraries::Entity::find_by_id(library_id.as_i64())
                .one(conn)
                .await?
                .ok_or_else(|| {
                    CoreError::NotFound(format!("Library {} not found", library_id.as_i64()))
                })?;
            let rfs = root_folders::Entity::find()
                .filter(root_folders::Column::LibraryId.eq(library.id))
                .order_by_asc(root_folders::Column::Id)
                .all(conn)
                .await?;
            let targets = version_targets::Entity::find()
                .filter(version_targets::Column::LibraryId.eq(library.id))
                .order_by_asc(version_targets::Column::Id)
                .all(conn)
                .await?;
            let mut excl_query = import_exclusions::Entity::find()
                .select_only()
                .column(import_exclusions::Column::TmdbId)
                .column(import_exclusions::Column::TvdbId);
            if library.media_type == MediaType::Movie.as_str() {
                excl_query = excl_query.filter(import_exclusions::Column::MediaType.eq("movie"));
            } else {
                // Sonarr v3 stores anime exclusions under "series"; match both.
                excl_query = excl_query
                    .filter(import_exclusions::Column::MediaType.is_in(["series", "anime"]));
            }
            let excl_rows: Vec<(Option<i32>, Option<i32>)> =
                excl_query.into_tuple().all(conn).await?;
            let mut excluded_tmdb_ids = HashSet::new();
            let mut excluded_tvdb_ids = HashSet::new();
            for (tmdb_opt, tvdb_opt) in excl_rows {
                if let Some(tid) = tmdb_opt.filter(|&n| n > 0) {
                    excluded_tmdb_ids.insert(tid);
                }
                if let Some(tvdb_id) = tvdb_opt.filter(|&n| n > 0) {
                    excluded_tvdb_ids.insert(tvdb_id);
                }
            }
            let default_tag_ids: Vec<TagId> = library_default_tags::Entity::find()
                .select_only()
                .column(library_default_tags::Column::TagId)
                .filter(library_default_tags::Column::LibraryId.eq(library.id))
                .into_tuple::<i64>()
                .all(conn)
                .await?
                .into_iter()
                .map(TagId::new)
                .collect();
            (
                library,
                rfs,
                targets,
                excluded_tmdb_ids,
                excluded_tvdb_ids,
                default_tag_ids,
            )
        };

        let media_type = MediaType::from_str(&library.media_type).unwrap_or(MediaType::Movie);
        let scan_profile_mode = ScanProfileMode::from_str(&library.scan_quality_profile_mode)
            .unwrap_or(ScanProfileMode::None);
        let scan_label_mode =
            ScanLabelMode::from_str(&library.scan_label_mode).unwrap_or(ScanLabelMode::Auto);
        let default_monitor_preset =
            MonitorPreset::from_str(&library.default_monitor_preset).unwrap_or(MonitorPreset::All);
        let default_min_avail =
            MinimumAvailability::from_str(&library.default_minimum_availability)
                .unwrap_or(MinimumAvailability::Released);
        let default_episode_ordering = if media_type == MediaType::Movie {
            EpisodeOrdering::TmdbAired
        } else {
            self.settings
                .get_metadata()
                .await
                .ok()
                .and_then(|m| EpisodeOrdering::from_str(&m.settings.default_episode_ordering).ok())
                .unwrap_or(EpisodeOrdering::TmdbAired)
        };
        let resolved_scan_profile_id = match scan_profile_mode {
            ScanProfileMode::None | ScanProfileMode::BestMatch => None,
            ScanProfileMode::LibraryDefault => library
                .default_quality_profile_id
                .map(QualityProfileId::new),
            ScanProfileMode::Explicit => library.scan_quality_profile_id.map(QualityProfileId::new),
        };
        let best_match_ctx = if scan_profile_mode == ScanProfileMode::BestMatch {
            let simple_profiles = self
                .quality
                .list_simple_domain_profiles_for_media_type(media_type)
                .await?;
            let ruleset = self.quality.compiled_ruleset().await?;
            let bad_groups = self.quality.active_bad_groups().await;
            Some(BestMatchContext {
                simple_profiles,
                ruleset,
                bad_groups,
            })
        } else {
            None
        };

        let profile_default_labels = self.quality.list_profile_default_labels().await?;

        Ok(LibraryScanContext {
            library,
            root_folders,
            targets,
            excluded_tmdb_ids,
            excluded_tvdb_ids,
            media_type,
            scan_label_mode,
            default_monitor_preset,
            default_min_avail,
            default_episode_ordering,
            scan_profile_mode,
            resolved_scan_profile_id,
            default_tag_ids,
            profile_default_labels,
            best_match_ctx,
        })
    }
}

async fn resolve_owned_target_dirs(
    rfs: &[(i64, String)],
    targets: &[(i64, String)],
) -> Result<(HashSet<PathBuf>, HashSet<PathBuf>), CoreError> {
    let rf_map: HashMap<i64, &str> = rfs.iter().map(|(id, p)| (*id, p.as_str())).collect();
    let target_dir_pairs: Vec<(String, String)> = targets
        .iter()
        .filter_map(|(rf_id, folder_path)| {
            rf_map
                .get(rf_id)
                .map(|r| ((*r).to_string(), folder_path.clone()))
        })
        .collect();
    tokio::task::spawn_blocking(move || {
        let mut owned = HashSet::new();
        let mut standalone_parents = HashSet::new();
        for (root_str, folder_str) in target_dir_pairs {
            let root = Path::new(&root_str);
            if let Ok(td) = resolve_target_dir(root, &folder_str) {
                let resolved = std::fs::canonicalize(&td).unwrap_or(td);
                if resolved.is_file()
                    && let Some(parent) = resolved.parent()
                {
                    let root_canon =
                        std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
                    if parent != root_canon {
                        standalone_parents.insert(parent.to_path_buf());
                    }
                }
                owned.insert(resolved);
            }
        }
        (owned, standalone_parents)
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("Resolve target dirs panicked: {e}")))
}

async fn discover_library_candidates(
    ctx: &LibraryScanContext,
    owned_dirs: HashSet<PathBuf>,
    owned_standalone_parents: &HashSet<PathBuf>,
    recycle_bin: Option<PathBuf>,
    cancel: &CancellationToken,
    report: &mut LibraryScanReport,
) -> Result<Vec<DiscoveredCandidate>, CoreError> {
    let mut discovered_candidates: Vec<DiscoveredCandidate> = Vec::new();
    let mut truncated = false;
    let mut discovered_file_budget = MAX_UNMATCHED_FILES;

    for rf in &ctx.root_folders {
        if cancel.is_cancelled() {
            return Err(CoreError::BadRequest("Library scan cancelled".to_string()));
        }
        let rf_path = PathBuf::from(&rf.path);
        let rf_check_path = rf_path.clone();
        let rf_check =
            tokio::task::spawn_blocking(move || match std::fs::metadata(&rf_check_path) {
                Ok(meta) if meta.is_dir() => Ok(()),
                Ok(_) => Err("path is not a directory".to_string()),
                Err(e) => Err(e.to_string()),
            })
            .await
            .unwrap_or_else(|e| Err(format!("probe panicked: {e}")));
        if let Err(reason) = rf_check {
            tracing::warn!(
                library_id = ctx.library.id,
                library = %ctx.library.name,
                root_folder = %rf.path,
                error = %reason,
                "root folder missing or inaccessible during library scan"
            );
            report.warnings.push(format!(
                "Root folder '{}' is missing or inaccessible ({reason})",
                rf.path
            ));
            continue;
        }
        if discovered_file_budget == 0 {
            truncated = true;
            continue;
        }
        let outcome = discover_unmatched_files(
            RootFolderId::new(rf.id),
            ctx.media_type,
            rf_path.clone(),
            owned_dirs.clone(),
            recycle_bin.clone(),
            discovered_file_budget,
            cancel,
        )
        .await?;
        if !outcome.walk_errors.is_empty() {
            let sample = outcome.walk_errors[0].as_str();
            tracing::warn!(
                library_id = ctx.library.id,
                library = %ctx.library.name,
                root_folder = %rf.path,
                walk_error_count = outcome.walk_errors.len(),
                first_error = %sample,
                "directory walk errors encountered during library discovery"
            );
            report.warnings.push(format!(
                "Root folder '{}' encountered {} discovery walk error(s) (first: {sample})",
                rf.path,
                outcome.walk_errors.len()
            ));
        }
        discovered_file_budget = discovered_file_budget.saturating_sub(outcome.files.len());
        if outcome.hit_cap {
            truncated = true;
        }

        discovered_candidates.extend(group_discovered_candidates(
            RootFolderId::new(rf.id),
            &rf_path,
            ctx.media_type,
            outcome.files,
            owned_standalone_parents,
            &mut report.unmatched_files,
        ));
    }
    if truncated {
        report.warnings.push(format!(
            "Disk discovery capped at {MAX_UNMATCHED_FILES} files"
        ));
    }

    Ok(discovered_candidates)
}
