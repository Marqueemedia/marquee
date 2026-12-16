use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Instant;

use chrono::Utc;
use marquee_db::entities::{
    import_exclusions, libraries, media_external_ids, media_files, media_items, root_folders,
    version_targets,
};
use marquee_domain::parser::parse_release_name;
use marquee_domain::quality::{CompiledRuleset, QualityProfile};
use marquee_domain::{
    EpisodeOrdering, ExternalIdProvider, LibraryId, MediaItemId, MediaType, MinimumAvailability,
    MonitorPreset, QualityProfileId, RootFolderId, ScanLabelMode, ScanProfileMode, SeriesType,
    SourceKind, VersionTargetId,
};
use marquee_integrations::metadata::{TmdbClient, TmdbSearchResult};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use tokio_util::sync::CancellationToken;

use crate::catalog::{
    UpsertAliasInput, UpsertEpisodeInput, UpsertMovieInput, UpsertSeasonInput, UpsertSeriesInput,
};
use crate::error::CoreError;
use crate::jobs::JobContext;
use crate::media_fs::{load_media_management_config, resolve_target_dir};
use crate::targets::{CreateVersionTargetInput, UpdateVersionTargetInput};
use super::{MAX_UNMATCHED_FILES, SCAN_DB_BATCH_CHUNK, ScannerService};
use super::discovery::{
    discover_unmatched_files, extract_embedded_tmdb_id, format_resolution_label,
    group_discovered_candidates,
};
use super::types::{DiscoveredCandidate, LibraryScanReport, ScanOptions, TargetScanReport};

struct BestMatchContext {
    simple_profiles: Vec<QualityProfile>,
    ruleset: Arc<CompiledRuleset>,
    bad_groups: Vec<String>,
}

struct LibraryScanContext {
    library: libraries::Model,
    root_folders: Vec<root_folders::Model>,
    targets: Vec<version_targets::Model>,
    excluded_tmdb_ids: HashSet<i32>,
    media_type: MediaType,
    scan_label_mode: ScanLabelMode,
    default_monitor_preset: MonitorPreset,
    default_min_avail: MinimumAvailability,
    resolved_scan_profile_id: Option<QualityProfileId>,
    best_match_ctx: Option<BestMatchContext>,
}

struct CandidateHints {
    leaf_name: String,
    fallback_title: String,
    fallback_year: Option<i32>,
    embedded_tmdb_id: Option<i32>,
    effective_edition: Option<String>,
    effective_resolution: Option<String>,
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

    pub async fn scan_library_with_progress(
        &self,
        library_id: LibraryId,
        opts: ScanOptions,
        cancel: CancellationToken,
        progress: Option<&JobContext>,
    ) -> Result<LibraryScanReport, CoreError> {
        let scan_started = Instant::now();
        let ctx = self.load_library_scan_context(library_id).await?;
        let cfg = load_media_management_config(&self.config_store).await?;
        let tmdb_client = self.settings.tmdb_client().await.ok();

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

        let (all_root_folders, all_targets) = {
            let conn = self.db.read().conn();
            let rfs = root_folders::Entity::find().all(conn).await?;
            let targets = version_targets::Entity::find().all(conn).await?;
            (rfs, targets)
        };
        let owned_dirs = resolve_owned_target_dirs(&all_root_folders, &all_targets).await?;
        let recycle_bin = cfg.recycle_bin_path.as_deref().map(PathBuf::from);
        let discovered_candidates = discover_library_candidates(
            &ctx,
            owned_dirs,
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
            "starting library scan"
        );

        if let Some(job_ctx) = progress {
            let _ = job_ctx
                .report_progress(
                    0,
                    total_i32,
                    Some(format!(
                        "Scanning '{}' ({} item(s))",
                        ctx.library.name, total_work
                    )),
                )
                .await;
        }

        // 1. Rescan existing targets (retrying TMDB match for any unmatched items when TMDB is configured).
        let prune_disabled_roots = if opts.prune_missing && !ctx.targets.is_empty() {
            self.probe_mass_prune_circuit_breaker(&ctx, &mut report)
                .await?
        } else {
            HashSet::new()
        };
        let tmdb_matched_items = if tmdb_client.is_some() && !ctx.targets.is_empty() {
            self.load_tmdb_matched_item_ids(&ctx.targets).await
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
            if let Some(job_ctx) = progress {
                let cur = i32::try_from(processed).unwrap_or(i32::MAX);
                let _ = job_ctx
                    .report_progress(
                        cur,
                        total_i32,
                        Some(format!(
                            "Scanning '{}': {}",
                            ctx.library.name, target.folder_path
                        )),
                    )
                    .await;
            }
            if let Some(ref client) = tmdb_client {
                self.maybe_rematch_existing_target(
                    target,
                    ctx.media_type,
                    client,
                    &ctx.excluded_tmdb_ids,
                    &tmdb_matched_items,
                    &mut attempted_rematch_items,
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
                .scan_target_inner(VersionTargetId::new(target.id), target_opts, cancel.clone())
                .await
            {
                Ok((target_report, target_warnings)) => {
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
            if let Some(job_ctx) = progress {
                let cur = i32::try_from(processed).unwrap_or(i32::MAX);
                let _ = job_ctx
                    .report_progress(
                        cur,
                        total_i32,
                        Some(format!(
                            "Scanning '{}': {}",
                            ctx.library.name, hints.fallback_title
                        )),
                    )
                    .await;
            }

            self.index_discovered_candidate(
                &ctx,
                candidate,
                hints,
                tmdb_client.as_ref(),
                opts,
                &cancel,
                &mut report,
            )
            .await?;

            processed += 1;
        }

        if let Some(job_ctx) = progress {
            let _ = job_ctx
                .report_progress(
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
        }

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
        let (library, root_folders, targets, excluded_tmdb_ids) = {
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
            let excluded_tmdb_ids: HashSet<i32> = import_exclusions::Entity::find()
                .filter(import_exclusions::Column::MediaType.eq(&library.media_type))
                .all(conn)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|e| e.tmdb_id)
                .collect();
            (library, rfs, targets, excluded_tmdb_ids)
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
        let resolved_scan_profile_id = match scan_profile_mode {
            ScanProfileMode::None | ScanProfileMode::BestMatch => None,
            ScanProfileMode::LibraryDefault => {
                library.default_quality_profile_id.map(QualityProfileId::new)
            }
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

        Ok(LibraryScanContext {
            library,
            root_folders,
            targets,
            excluded_tmdb_ids,
            media_type,
            scan_label_mode,
            default_monitor_preset,
            default_min_avail,
            resolved_scan_profile_id,
            best_match_ctx,
        })
    }

    /// Library-level mass-prune circuit breaker: for any root folder owning >= 5
    /// targets with existing `media_files`, probe expected target paths before
    /// scanning. If >= 80% appear missing/inaccessible in a single pass, disable
    /// pruning for that root folder so a degraded/unmounted NAS share cannot wipe
    /// or unmonitor the library.
    async fn probe_mass_prune_circuit_breaker(
        &self,
        ctx: &LibraryScanContext,
        report: &mut LibraryScanReport,
    ) -> Result<HashSet<i64>, CoreError> {
        const MIN_TARGETS_FOR_BREAKER: usize = 5;
        const MISSING_THRESHOLD_PCT: usize = 80;

        let target_ids: Vec<i64> = ctx.targets.iter().map(|t| t.id).collect();
        let targets_with_files: HashSet<i64> = {
            let conn = self.db.read().conn();
            let mut with_files = HashSet::new();
            for chunk in target_ids.chunks(SCAN_DB_BATCH_CHUNK) {
                let rows: Vec<i64> = media_files::Entity::find()
                    .select_only()
                    .column(media_files::Column::VersionTargetId)
                    .filter(media_files::Column::VersionTargetId.is_in(chunk.to_vec()))
                    .into_tuple()
                    .all(conn)
                    .await?;
                with_files.extend(rows);
            }
            with_files
        };

        let rf_path_by_id: HashMap<i64, String> = ctx
            .root_folders
            .iter()
            .map(|rf| (rf.id, rf.path.clone()))
            .collect();
        let mut by_root: HashMap<i64, Vec<String>> = HashMap::new();
        for t in &ctx.targets {
            if targets_with_files.contains(&t.id) {
                by_root
                    .entry(t.root_folder_id)
                    .or_default()
                    .push(t.folder_path.clone());
            }
        }

        let probe_specs: Vec<(i64, String, Vec<String>)> = by_root
            .into_iter()
            .filter(|(_, folders)| folders.len() >= MIN_TARGETS_FOR_BREAKER)
            .filter_map(|(rf_id, folders)| {
                rf_path_by_id
                    .get(&rf_id)
                    .map(|rf_path| (rf_id, rf_path.clone(), folders))
            })
            .collect();

        if probe_specs.is_empty() {
            return Ok(HashSet::new());
        }

        let tripped = tokio::task::spawn_blocking(move || {
            let mut tripped_roots = Vec::new();
            for (rf_id, rf_path, folders) in probe_specs {
                let total = folders.len();
                let root = Path::new(&rf_path);
                let mut missing_or_error = 0usize;
                for folder_rel in &folders {
                    let accessible = resolve_target_dir(root, folder_rel)
                        .ok()
                        .and_then(|dir| std::fs::metadata(&dir).ok())
                        .is_some();
                    if !accessible {
                        missing_or_error += 1;
                    }
                }
                if missing_or_error.saturating_mul(100)
                    >= total.saturating_mul(MISSING_THRESHOLD_PCT)
                {
                    tripped_roots.push((rf_id, rf_path, missing_or_error, total));
                }
            }
            tripped_roots
        })
        .await
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Mass-prune circuit breaker probe panicked: {e}"
            ))
        })?;

        let mut prune_disabled_roots = HashSet::new();
        for (rf_id, rf_path, missing_count, total) in tripped {
            tracing::error!(
                library_id = ctx.library.id,
                library = %ctx.library.name,
                root_folder_id = rf_id,
                root_folder = %rf_path,
                missing_targets = missing_count,
                total_targets_with_files = total,
                "mass-prune circuit breaker tripped: >= 80% of targets with media files appear missing or inaccessible; disabling pruning for this root folder"
            );
            report.warnings.push(format!(
                "Mass-prune circuit breaker tripped for root folder '{rf_path}': {missing_count}/{total} targets with media files appear missing or inaccessible; pruning disabled for safety"
            ));
            prune_disabled_roots.insert(rf_id);
        }

        Ok(prune_disabled_roots)
    }

    async fn load_tmdb_matched_item_ids(&self, targets: &[version_targets::Model]) -> HashSet<i64> {
        let item_ids: Vec<i64> = targets
            .iter()
            .map(|t| t.media_item_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let conn = self.db.read().conn();
        let mut matched = HashSet::new();
        for chunk in item_ids.chunks(500) {
            if let Ok(rows) = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::MediaItemId.is_in(chunk.to_vec()))
                .filter(media_external_ids::Column::Provider.is_in([
                    ExternalIdProvider::TmdbMovie.as_str(),
                    ExternalIdProvider::TmdbTv.as_str(),
                ]))
                .all(conn)
                .await
            {
                matched.extend(rows.into_iter().map(|r| r.media_item_id));
            }
        }
        matched
    }

    #[allow(clippy::too_many_arguments)]
    async fn maybe_rematch_existing_target(
        &self,
        target: &version_targets::Model,
        media_type: MediaType,
        client: &TmdbClient,
        excluded_tmdb_ids: &HashSet<i32>,
        tmdb_matched_items: &HashSet<i64>,
        attempted_rematch_items: &mut HashSet<i64>,
        report: &mut LibraryScanReport,
    ) {
        if tmdb_matched_items.contains(&target.media_item_id)
            || !attempted_rematch_items.insert(target.media_item_id)
        {
            return;
        }
        let leaf_name = target
            .folder_path
            .rsplit('/')
            .next()
            .unwrap_or(&target.folder_path);
        let parent_name = target
            .folder_path
            .rsplit_once('/')
            .map(|(dir, _)| dir.rsplit('/').next().unwrap_or(dir));
        let parsed = parse_release_name(leaf_name);
        let parent_parsed = parent_name.map(parse_release_name);
        let title_hint = if !parsed.title.trim().is_empty() {
            parsed.title.as_str()
        } else if let Some(pt) = parent_parsed
            .as_ref()
            .map(|p| p.title.trim())
            .filter(|t| !t.is_empty())
        {
            pt
        } else {
            leaf_name
        };
        let year_hint = parsed
            .year
            .or_else(|| parent_parsed.as_ref().and_then(|p| p.year));
        let embedded_id = extract_embedded_tmdb_id(leaf_name)
            .or_else(|| parent_name.and_then(extract_embedded_tmdb_id));
        let matched_tid =
            search_tmdb_id(client, media_type, title_hint, year_hint, embedded_id).await;

        if let Some(tid) = matched_tid
            && !excluded_tmdb_ids.contains(&tid)
        {
            match self
                .catalog
                .rematch_media_item_with_settings(
                    MediaItemId::new(target.media_item_id),
                    client,
                    tid,
                    true,
                    Some(&self.quality),
                    Some(&self.settings),
                )
                .await
            {
                Ok(updated) => {
                    report.tmdb_matched += 1;
                    tracing::info!(
                        media_item_id = %updated.id,
                        original_media_item_id = target.media_item_id,
                        merged = updated.id.as_i64() != target.media_item_id,
                        tmdb_id = tid,
                        folder = %target.folder_path,
                        "auto-matched previously unmatched item via TMDB"
                    );
                }
                Err(err) => {
                    tracing::debug!(
                        media_item_id = target.media_item_id,
                        tmdb_id = tid,
                        error = %err,
                        "skipping auto-rematch for existing item"
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn index_discovered_candidate(
        &self,
        ctx: &LibraryScanContext,
        candidate: DiscoveredCandidate,
        hints: CandidateHints,
        tmdb_client: Option<&TmdbClient>,
        opts: ScanOptions,
        cancel: &CancellationToken,
        report: &mut LibraryScanReport,
    ) -> Result<(), CoreError> {
        let upsert_outcome = self
            .match_and_upsert_discovered_item(
                ctx.media_type,
                &hints.fallback_title,
                hints.fallback_year,
                hints.embedded_tmdb_id,
                tmdb_client,
                &ctx.excluded_tmdb_ids,
            )
            .await;

        let (media_item_id, was_tmdb_matched) = match upsert_outcome {
            Ok(Some(res)) => res,
            Ok(None) => return Ok(()), // Excluded via import_exclusions
            Err(err) => {
                tracing::warn!(
                    library_id = ctx.library.id,
                    folder = %candidate.folder_rel,
                    error = %err,
                    "failed to index discovered item"
                );
                report
                    .warnings
                    .push(format!("Failed to index '{}': {err}", candidate.folder_rel));
                report.unmatched_files.extend(candidate.files);
                return Ok(());
            }
        };

        if was_tmdb_matched {
            report.tmdb_matched += 1;
        } else {
            // Keep unmatched files reported for visibility & Fix Match workflows.
            report.unmatched_files.extend(candidate.files.clone());
        }

        // Guard against duplicate target creation if another scan or concurrent request
        // already registered this (root_folder_id, folder_path).
        let existing_target = {
            let conn = self.db.read().conn();
            version_targets::Entity::find()
                .filter(version_targets::Column::RootFolderId.eq(candidate.root_folder_id.as_i64()))
                .filter(version_targets::Column::FolderPath.eq(&candidate.folder_rel))
                .one(conn)
                .await?
        };
        if let Some(existing) = existing_target {
            if let Ok(target_report) = self
                .scan_target(VersionTargetId::new(existing.id), opts, cancel.clone())
                .await
            {
                merge_target_scan_report(report, target_report);
            }
            return Ok(());
        }

        let target_label = self
            .pick_target_label(
                media_item_id,
                LibraryId::new(ctx.library.id),
                &ctx.library.name,
                ctx.scan_label_mode,
                ctx.library.scan_custom_label.as_deref(),
                hints.effective_edition.as_deref(),
                hints.effective_resolution.as_deref(),
                candidate.is_multi_version_sibling,
                &hints.leaf_name,
                None,
            )
            .await
            .unwrap_or_else(|_| "Default".to_string());

        let create_res = self
            .targets
            .create_target(CreateVersionTargetInput {
                media_item_id,
                library_id: LibraryId::new(ctx.library.id),
                root_folder_id: candidate.root_folder_id,
                label: target_label,
                folder_path: candidate.folder_rel.clone(),
                quality_profile_id: ctx.resolved_scan_profile_id,
                monitored: ctx.library.monitor_on_scan,
                monitor_preset: ctx.default_monitor_preset,
                edition: hints.effective_edition.clone(),
                preferred_language: None,
                minimum_availability: ctx.default_min_avail,
                use_season_folders: if candidate.is_standalone_file {
                    false
                } else {
                    ctx.library.default_use_season_folders
                },
                source_kind: SourceKind::Scan,
                tag_ids: Vec::new(),
                inherit_library_defaults: false,
            })
            .await;

        let created_target = match create_res {
            Ok(t) => t,
            Err(err) => {
                tracing::warn!(
                    library_id = ctx.library.id,
                    folder = %candidate.folder_rel,
                    error = %err,
                    "failed creating version target during scan"
                );
                report.warnings.push(format!(
                    "Failed creating target for '{}': {err}",
                    candidate.folder_rel
                ));
                return Ok(());
            }
        };

        report.items_discovered += 1;
        match self
            .scan_target(created_target.summary.id, opts, cancel.clone())
            .await
        {
            Ok(target_report) => {
                merge_target_scan_report(report, target_report);
                self.refine_newly_scanned_target_label(
                    ctx,
                    created_target.summary.id,
                    media_item_id,
                    &created_target.summary.label,
                    hints.effective_edition.as_deref(),
                    candidate.is_multi_version_sibling,
                    &hints.leaf_name,
                    report,
                )
                .await;
                if let Some(ref best_match_ctx) = ctx.best_match_ctx {
                    self.assign_best_match_simple_profile(
                        &ctx.library,
                        ctx.media_type,
                        created_target.summary.id,
                        media_item_id,
                        best_match_ctx,
                        report,
                    )
                    .await;
                }
            }
            Err(err) => {
                if cancel.is_cancelled() {
                    return Err(err);
                }
                tracing::warn!(
                    library_id = ctx.library.id,
                    target_id = %created_target.summary.id,
                    folder = %candidate.folder_rel,
                    error = %err,
                    "failed scanning newly created target"
                );
                report.warnings.push(format!(
                    "Newly discovered target '{}' scan failed: {err}",
                    candidate.folder_rel
                ));
            }
        }
        Ok(())
    }

    async fn assign_best_match_simple_profile(
        &self,
        library: &libraries::Model,
        media_type: MediaType,
        target_id: VersionTargetId,
        media_item_id: MediaItemId,
        best_match_ctx: &BestMatchContext,
        report: &mut LibraryScanReport,
    ) {
        let (scanned_files, item_meta) = {
            let conn = self.db.read().conn();
            let files = media_files::Entity::find()
                .filter(media_files::Column::VersionTargetId.eq(target_id.as_i64()))
                .all(conn)
                .await
                .unwrap_or_default();
            let item = media_items::Entity::find_by_id(media_item_id.as_i64())
                .one(conn)
                .await
                .ok()
                .flatten();
            (files, item)
        };
        let runtime_mins = item_meta.as_ref().and_then(|m| m.runtime_mins);
        let original_language = item_meta
            .as_ref()
            .and_then(|m| m.original_language.as_deref());
        let match_files: Vec<marquee_domain::quality::ProfileMatchFile<'_>> = scanned_files
            .iter()
            .map(|f| {
                let name = f
                    .original_filename
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&f.relative_path);
                marquee_domain::quality::ProfileMatchFile {
                    release_name: name,
                    quality_tier: f.quality_tier.as_deref(),
                    size_bytes: u64::try_from(f.size_bytes).ok().filter(|&s| s > 0),
                    runtime_mins,
                    original_language,
                }
            })
            .collect();

        if let Some(matched_pid) = marquee_domain::quality::select_best_matching_simple_profile(
            media_type.as_str(),
            &match_files,
            &best_match_ctx.simple_profiles,
            &best_match_ctx.ruleset,
            &best_match_ctx.bad_groups,
            library.default_quality_profile_id.map(QualityProfileId::new),
        ) && let Err(err) = self
            .targets
            .update_target(
                target_id,
                UpdateVersionTargetInput {
                    quality_profile_id: Some(Some(matched_pid)),
                    ..Default::default()
                },
            )
            .await
        {
            tracing::warn!(
                library_id = library.id,
                target_id = %target_id,
                profile_id = %matched_pid,
                error = %err,
                "failed assigning best-match simple quality profile"
            );
            report.warnings.push(format!(
                "Failed assigning best-match profile to target {target_id}: {err}"
            ));
        }
    }

    /// After `scan_target` populates real `ffprobe` / media-file metadata (resolution & edition),
    /// refine a newly discovered target's placeholder `"Default"` label when the library's
    /// `scan_label_mode` prefers a more descriptive label (e.g. `"4K"`, `"1080p"`, `"Director's Cut"`).
    #[allow(clippy::too_many_arguments)]
    async fn refine_newly_scanned_target_label(
        &self,
        ctx: &LibraryScanContext,
        target_id: VersionTargetId,
        media_item_id: MediaItemId,
        initial_label: &str,
        initial_edition: Option<&str>,
        is_multi_version_sibling: bool,
        leaf_hint: &str,
        report: &mut LibraryScanReport,
    ) {
        if initial_label != "Default" {
            return;
        }
        if ctx.scan_label_mode == ScanLabelMode::Default && !is_multi_version_sibling {
            return;
        }

        let (probed_resolution, probed_edition) = {
            let conn = self.db.read().conn();
            let target_row = version_targets::Entity::find_by_id(target_id.as_i64())
                .one(conn)
                .await
                .ok()
                .flatten();
            let res = target_row.as_ref().and_then(|t| t.best_resolution.clone());
            let mut ed = target_row
                .as_ref()
                .and_then(|t| t.edition.clone())
                .or_else(|| initial_edition.map(ToString::to_string));
            if ed.is_none()
                && let Ok(files) = media_files::Entity::find()
                    .filter(media_files::Column::VersionTargetId.eq(target_id.as_i64()))
                    .all(conn)
                    .await
            {
                ed = files.into_iter().find_map(|f| f.edition);
            }
            (res, ed)
        };

        if probed_resolution.is_none() && probed_edition.is_none() {
            return;
        }

        let Ok(refined) = self
            .pick_target_label(
                media_item_id,
                LibraryId::new(ctx.library.id),
                &ctx.library.name,
                ctx.scan_label_mode,
                ctx.library.scan_custom_label.as_deref(),
                probed_edition.as_deref(),
                probed_resolution.as_deref(),
                is_multi_version_sibling,
                leaf_hint,
                Some(target_id),
            )
            .await
        else {
            return;
        };

        if refined == initial_label {
            return;
        }

        if let Err(err) = self
            .targets
            .update_target(
                target_id,
                UpdateVersionTargetInput {
                    label: Some(refined.clone()),
                    edition: if initial_edition.is_none() && probed_edition.is_some() {
                        Some(probed_edition)
                    } else {
                        None
                    },
                    ..Default::default()
                },
            )
            .await
        {
            tracing::warn!(
                library_id = ctx.library.id,
                target_id = %target_id,
                refined_label = %refined,
                error = %err,
                "failed refining newly scanned target label after probe"
            );
            report.warnings.push(format!(
                "Failed refining label for target {target_id}: {err}"
            ));
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn pick_target_label(
        &self,
        media_item_id: MediaItemId,
        library_id: LibraryId,
        library_name: &str,
        mode: ScanLabelMode,
        custom_label: Option<&str>,
        edition: Option<&str>,
        resolution: Option<&str>,
        is_multi_version_sibling: bool,
        leaf_hint: &str,
        exclude_target_id: Option<VersionTargetId>,
    ) -> Result<String, CoreError> {
        let existing = {
            let conn = self.db.read().conn();
            let mut q = version_targets::Entity::find()
                .filter(version_targets::Column::MediaItemId.eq(media_item_id.as_i64()))
                .filter(version_targets::Column::LibraryId.eq(library_id.as_i64()));
            if let Some(ex_id) = exclude_target_id {
                q = q.filter(version_targets::Column::Id.ne(ex_id.as_i64()));
            }
            q.all(conn).await?
        };
        let has_existing = !existing.is_empty();
        let used: HashSet<String> = existing
            .into_iter()
            .map(|t| t.label.to_ascii_lowercase())
            .collect();

        let clean_edition = edition.map(str::trim).filter(|s| !s.is_empty());
        let clean_library = library_name.trim();
        let clean_custom = custom_label.map(str::trim).filter(|s| !s.is_empty());
        let res_label = format_resolution_label(resolution);

        let mut preferred_candidates: Vec<String> = Vec::new();
        match mode {
            ScanLabelMode::Auto => {
                // Lead with Edition (permanent identity); disambiguate with resolution when needed.
                if let Some(ed) = clean_edition {
                    if (has_existing || is_multi_version_sibling)
                        && let Some(rl) = res_label
                    {
                        preferred_candidates.push(format!("{ed} {rl}"));
                    }
                    preferred_candidates.push(ed.to_string());
                    if let Some(rl) = res_label {
                        preferred_candidates.push(format!("{ed} {rl}"));
                    }
                }
                if let Some(rl) = res_label {
                    preferred_candidates.push(rl.to_string());
                }
                preferred_candidates.push("Default".to_string());
            }
            ScanLabelMode::LibraryName => {
                if let Some(ed) = clean_edition {
                    preferred_candidates.push(ed.to_string());
                    if let Some(rl) = res_label {
                        preferred_candidates.push(format!("{ed} {rl}"));
                    }
                    if !clean_library.is_empty() {
                        preferred_candidates.push(format!("{clean_library} ({ed})"));
                    }
                }
                if !clean_library.is_empty() {
                    preferred_candidates.push(clean_library.to_string());
                }
                if let Some(rl) = res_label {
                    preferred_candidates.push(rl.to_string());
                    if !clean_library.is_empty() {
                        preferred_candidates.push(format!("{clean_library} {rl}"));
                    }
                }
                preferred_candidates.push("Default".to_string());
            }
            ScanLabelMode::Default => {
                // Conservative: keep "Default" on single-version theatrical titles; only
                // disambiguate explicit editions and multi-version siblings.
                if let Some(ed) = clean_edition {
                    preferred_candidates.push(ed.to_string());
                    if let Some(rl) = res_label {
                        preferred_candidates.push(format!("{ed} {rl}"));
                    }
                }
                if (has_existing || is_multi_version_sibling)
                    && let Some(rl) = res_label
                {
                    preferred_candidates.push(rl.to_string());
                }
                if !has_existing && clean_edition.is_none() && !is_multi_version_sibling {
                    preferred_candidates.push("Default".to_string());
                }
                if let Some(rl) = res_label {
                    preferred_candidates.push(rl.to_string());
                }
                preferred_candidates.push("Default".to_string());
            }
            ScanLabelMode::Custom => {
                if let Some(custom) = clean_custom {
                    if let Some(ed) = clean_edition {
                        preferred_candidates.push(format!("{custom} ({ed})"));
                        preferred_candidates.push(ed.to_string());
                        if let Some(rl) = res_label {
                            preferred_candidates.push(format!("{custom} ({ed} {rl})"));
                            preferred_candidates.push(format!("{ed} {rl}"));
                        }
                    }
                    preferred_candidates.push(custom.to_string());
                    if let Some(rl) = res_label {
                        preferred_candidates.push(format!("{custom} {rl}"));
                        preferred_candidates.push(rl.to_string());
                    }
                } else {
                    if let Some(ed) = clean_edition {
                        preferred_candidates.push(ed.to_string());
                    }
                    if let Some(rl) = res_label {
                        preferred_candidates.push(rl.to_string());
                    }
                }
                preferred_candidates.push("Default".to_string());
            }
        }

        for candidate in &preferred_candidates {
            if !used.contains(&candidate.to_ascii_lowercase()) {
                return Ok(candidate.clone());
            }
        }

        let clean_leaf: String = leaf_hint.chars().take(48).collect();
        if !clean_leaf.is_empty() && !used.contains(&clean_leaf.to_ascii_lowercase()) {
            return Ok(clean_leaf);
        }

        let base = clean_edition
            .or((mode == ScanLabelMode::Custom).then_some(clean_custom).flatten())
            .or(res_label)
            .or((mode == ScanLabelMode::LibraryName && !clean_library.is_empty())
                .then_some(clean_library))
            .unwrap_or("Default");
        for idx in 2..=999 {
            let candidate = format!("{base} #{idx}");
            if !used.contains(&candidate.to_ascii_lowercase()) {
                return Ok(candidate);
            }
        }
        Ok(format!("{base} ({})", Utc::now().timestamp()))
    }

    async fn match_and_upsert_discovered_item(
        &self,
        media_type: MediaType,
        fallback_title: &str,
        fallback_year: Option<i32>,
        embedded_tmdb_id: Option<i32>,
        tmdb: Option<&TmdbClient>,
        excluded_tmdb_ids: &HashSet<i32>,
    ) -> Result<Option<(MediaItemId, bool)>, CoreError> {
        if media_type == MediaType::Movie {
            self.match_and_upsert_discovered_movie(
                fallback_title,
                fallback_year,
                embedded_tmdb_id,
                tmdb,
                excluded_tmdb_ids,
            )
            .await
        } else {
            self.match_and_upsert_discovered_series(
                media_type,
                fallback_title,
                fallback_year,
                embedded_tmdb_id,
                tmdb,
                excluded_tmdb_ids,
            )
            .await
        }
    }

    async fn match_and_upsert_discovered_movie(
        &self,
        fallback_title: &str,
        fallback_year: Option<i32>,
        embedded_tmdb_id: Option<i32>,
        tmdb: Option<&TmdbClient>,
        excluded_tmdb_ids: &HashSet<i32>,
    ) -> Result<Option<(MediaItemId, bool)>, CoreError> {
        if let Some(client) = tmdb
            && let Some(tid) = search_tmdb_id(
                client,
                MediaType::Movie,
                fallback_title,
                fallback_year,
                embedded_tmdb_id,
            )
            .await
        {
            if excluded_tmdb_ids.contains(&tid) {
                tracing::info!(
                    title = %fallback_title,
                    tmdb_id = tid,
                    "skipping excluded movie during library scan"
                );
                return Ok(None);
            }
            match client.movie_details(tid).await {
                Ok(details) => {
                    let mut external_ids = vec![(
                        ExternalIdProvider::TmdbMovie,
                        details.tmdb_id.to_string(),
                    )];
                    if let Some(ref imdb) = details.imdb_id {
                        external_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
                    }
                    let mut aliases = Vec::new();
                    if let Some(orig) = details
                        .original_title
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(&details.title))
                    {
                        aliases.push(UpsertAliasInput {
                            alias: orig.to_string(),
                            language: details.original_language.clone(),
                            source: "tmdb".to_string(),
                        });
                    }
                    let col_tmdb_id = details.collection_tmdb_id;
                    let item = self
                        .catalog
                        .upsert_movie(UpsertMovieInput {
                            title: details.title,
                            year: details.year.or(fallback_year),
                            overview: details.overview,
                            status: Some(details.status),
                            poster_url: details.poster_url,
                            backdrop_url: details.backdrop_url,
                            runtime_mins: details.runtime_mins,
                            content_rating: details.content_rating,
                            original_language: details.original_language,
                            collection_id: None,
                            in_cinemas_date: details.in_cinemas_date,
                            digital_release_date: details.digital_release_date,
                            physical_release_date: details.physical_release_date,
                            external_ids,
                            aliases,
                            genres: details.genres,
                            synced_now: true,
                        })
                        .await?;
                    if let Some(col_tid) = col_tmdb_id
                        && let Err(err) = self
                            .catalog
                            .ensure_collection_from_tmdb(client, col_tid)
                            .await
                    {
                        tracing::warn!(
                            media_item_id = %item.id,
                            collection_tmdb_id = col_tid,
                            error = %err,
                            "failed syncing collection during library scan"
                        );
                    }
                    return Ok(Some((item.id, true)));
                }
                Err(err) => {
                    tracing::warn!(
                        title = %fallback_title,
                        tmdb_id = tid,
                        error = %err,
                        "failed fetching TMDB movie details during scan; creating unmatched item"
                    );
                }
            }
        }

        let item = self
            .catalog
            .upsert_movie(UpsertMovieInput {
                title: fallback_title.to_string(),
                year: fallback_year,
                overview: None,
                status: Some("released".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: None,
                content_rating: None,
                original_language: None,
                collection_id: None,
                in_cinemas_date: None,
                digital_release_date: None,
                physical_release_date: None,
                external_ids: Vec::new(),
                aliases: Vec::new(),
                genres: Vec::new(),
                synced_now: false,
            })
            .await?;
        Ok(Some((item.id, false)))
    }

    async fn match_and_upsert_discovered_series(
        &self,
        media_type: MediaType,
        fallback_title: &str,
        fallback_year: Option<i32>,
        embedded_tmdb_id: Option<i32>,
        tmdb: Option<&TmdbClient>,
        excluded_tmdb_ids: &HashSet<i32>,
    ) -> Result<Option<(MediaItemId, bool)>, CoreError> {
        let series_type = if media_type == MediaType::Anime {
            SeriesType::Anime
        } else {
            SeriesType::Standard
        };

        if let Some(client) = tmdb
            && let Some(tid) = search_tmdb_id(
                client,
                media_type,
                fallback_title,
                fallback_year,
                embedded_tmdb_id,
            )
            .await
        {
            if excluded_tmdb_ids.contains(&tid) {
                tracing::info!(
                    title = %fallback_title,
                    tmdb_id = tid,
                    "skipping excluded series during library scan"
                );
                return Ok(None);
            }
            match client.tv_details(tid).await {
                Ok(details) => {
                    // Fetch season episodes outside any DB transaction.
                    let mut seasons_input = Vec::new();
                    for s in &details.seasons {
                        let eps = match client.tv_season_episodes(tid, s.season_number).await {
                            Ok(eps) => eps,
                            Err(err) => {
                                tracing::warn!(
                                    tmdb_id = tid,
                                    season = s.season_number,
                                    error = %err,
                                    "failed fetching TMDB season episodes during library scan"
                                );
                                Vec::new()
                            }
                        };
                        seasons_input.push(UpsertSeasonInput {
                            season_number: s.season_number,
                            name: s.name.clone(),
                            overview: s.overview.clone(),
                            poster_url: s.poster_url.clone(),
                            air_date: s.air_date.clone(),
                            episodes: eps
                                .into_iter()
                                .map(|e| UpsertEpisodeInput {
                                    episode_number: e.episode_number,
                                    absolute_number: None,
                                    scene_season_number: None,
                                    scene_episode_number: None,
                                    scene_absolute_number: None,
                                    title: e.title,
                                    overview: e.overview,
                                    air_date: e.air_date,
                                    air_timestamp: None,
                                    runtime_mins: e.runtime_mins,
                                })
                                .collect(),
                        });
                    }

                    let mut external_ids =
                        vec![(ExternalIdProvider::TmdbTv, details.tmdb_id.to_string())];
                    if let Some(tvdb) = details.tvdb_id {
                        external_ids.push((ExternalIdProvider::Tvdb, tvdb.to_string()));
                    }
                    if let Some(ref imdb) = details.imdb_id {
                        external_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
                    }
                    let mut aliases = Vec::new();
                    if let Some(orig) = details
                        .original_name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(&details.title))
                    {
                        aliases.push(UpsertAliasInput {
                            alias: orig.to_string(),
                            language: details.original_language.clone(),
                            source: "tmdb".to_string(),
                        });
                    }
                    let default_ordering = self
                        .settings
                        .get_metadata()
                        .await
                        .ok()
                        .and_then(|m| {
                            EpisodeOrdering::from_str(&m.settings.default_episode_ordering).ok()
                        })
                        .unwrap_or(EpisodeOrdering::TmdbAired);
                    let item = self
                        .catalog
                        .upsert_series(UpsertSeriesInput {
                            media_type,
                            title: details.title,
                            year: details.year.or(fallback_year),
                            overview: details.overview,
                            status: Some(details.status),
                            poster_url: details.poster_url,
                            backdrop_url: details.backdrop_url,
                            runtime_mins: details.runtime_mins,
                            content_rating: details.content_rating,
                            original_language: details.original_language,
                            series_type,
                            broadcast_type: None,
                            network_name: details.network_name,
                            episode_ordering: default_ordering,
                            tmdb_episode_group_id: None,
                            external_ids,
                            aliases,
                            genres: details.genres,
                            synced_now: true,
                        })
                        .await?;
                    if !seasons_input.is_empty() {
                        let _ = self
                            .catalog
                            .sync_seasons_and_episodes(
                                item.id,
                                seasons_input,
                                Some(&self.quality),
                            )
                            .await;
                    }
                    return Ok(Some((item.id, true)));
                }
                Err(err) => {
                    tracing::warn!(
                        title = %fallback_title,
                        tmdb_id = tid,
                        error = %err,
                        "failed fetching TMDB TV details during scan; creating unmatched item"
                    );
                }
            }
        }

        let item = self
            .catalog
            .upsert_series(UpsertSeriesInput {
                media_type,
                title: fallback_title.to_string(),
                year: fallback_year,
                overview: None,
                status: Some("continuing".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: None,
                content_rating: None,
                original_language: None,
                series_type,
                broadcast_type: None,
                network_name: None,
                episode_ordering: EpisodeOrdering::TmdbAired,
                tmdb_episode_group_id: None,
                external_ids: Vec::new(),
                aliases: Vec::new(),
                genres: Vec::new(),
                synced_now: false,
            })
            .await?;
        Ok(Some((item.id, false)))
    }
}

async fn resolve_owned_target_dirs(
    rfs: &[root_folders::Model],
    targets: &[version_targets::Model],
) -> Result<HashSet<PathBuf>, CoreError> {
    let rf_map: HashMap<i64, String> = rfs.iter().map(|r| (r.id, r.path.clone())).collect();
    let target_dir_pairs: Vec<(String, String)> = targets
        .iter()
        .filter_map(|t| {
            rf_map
                .get(&t.root_folder_id)
                .map(|r| (r.clone(), t.folder_path.clone()))
        })
        .collect();
    tokio::task::spawn_blocking(move || {
        let mut set = HashSet::new();
        for (root_str, folder_str) in target_dir_pairs {
            if let Ok(td) = resolve_target_dir(Path::new(&root_str), &folder_str) {
                if let Ok(canon) = std::fs::canonicalize(&td) {
                    set.insert(canon);
                } else {
                    set.insert(td);
                }
            }
        }
        set
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("Resolve target dirs panicked: {e}")))
}

async fn discover_library_candidates(
    ctx: &LibraryScanContext,
    owned_dirs: HashSet<PathBuf>,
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
        let rf_check = tokio::task::spawn_blocking(move || match std::fs::metadata(&rf_check_path) {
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
        let (found, hit_cap) = discover_unmatched_files(
            RootFolderId::new(rf.id),
            rf_path,
            owned_dirs.clone(),
            recycle_bin.clone(),
            discovered_file_budget,
        )
        .await?;
        discovered_file_budget = discovered_file_budget.saturating_sub(found.len());
        if hit_cap {
            truncated = true;
        }

        discovered_candidates.extend(group_discovered_candidates(
            RootFolderId::new(rf.id),
            ctx.media_type,
            found,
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

fn restore_time_colon_variant(norm: &str) -> Option<String> {
    let tokens: Vec<&str> = norm.split_whitespace().collect();
    if tokens.len() < 2 {
        return None;
    }
    // Pattern A: `"3 10 to yuma"` -> `"3:10 to yuma"`, `"11 14"` -> `"11:14"`
    // (1-2 digit hour 0..=23 + 2 digit minute 00..=59).
    if (1..=2).contains(&tokens[0].len())
        && tokens[0].bytes().all(|b| b.is_ascii_digit())
        && tokens[0].parse::<u8>().is_ok_and(|h| h <= 23)
        && tokens[1].len() == 2
        && tokens[1].bytes().all(|b| b.is_ascii_digit())
        && tokens[1].parse::<u8>().is_ok_and(|m| m < 60)
    {
        return if tokens.len() >= 3 {
            Some(format!("{}:{} {}", tokens[0], tokens[1], tokens[2..].join(" ")))
        } else {
            Some(format!("{}:{}", tokens[0], tokens[1]))
        };
    }
    // Pattern B: `"310 to yuma"` -> `"3:10 to yuma"` (3 digits where last 2 are 00..=59, followed by words)
    if tokens[0].len() == 3
        && tokens[0].bytes().all(|b| b.is_ascii_digit())
        && tokens[0][1..].parse::<u8>().is_ok_and(|m| m < 60)
        && tokens[1].chars().any(|c| c.is_alphabetic())
    {
        return Some(format!(
            "{}:{} {}",
            &tokens[0][..1],
            &tokens[0][1..],
            tokens[1..].join(" ")
        ));
    }
    None
}

fn split_trailing_sequel_digit_variant(norm: &str) -> Option<String> {
    let mut changed = false;
    let mut out = Vec::new();
    for tok in norm.split_whitespace() {
        let bytes = tok.as_bytes();
        if bytes.len() >= 4
            && bytes[bytes.len() - 1].is_ascii_digit()
            && bytes[..bytes.len() - 1]
                .iter()
                .all(|b| b.is_ascii_alphabetic())
        {
            out.push(format!(
                "{} {}",
                &tok[..bytes.len() - 1],
                &tok[bytes.len() - 1..]
            ));
            changed = true;
        } else {
            out.push(tok.to_string());
        }
    }
    changed.then(|| out.join(" "))
}

fn build_tmdb_search_queries(title: &str) -> Vec<String> {
    let mut queries: Vec<String> = Vec::new();
    let mut push_unique = |cand: String| {
        let trimmed = cand.trim();
        if !trimmed.is_empty() && !queries.iter().any(|q| q.eq_ignore_ascii_case(trimmed)) {
            queries.push(trimmed.to_string());
        }
    };

    push_unique(title.to_string());

    let folded = normalize_match_title(title);
    if !folded.is_empty() {
        push_unique(folded.clone());
        if let Some(time_variant) = restore_time_colon_variant(&folded) {
            push_unique(time_variant);
        }
        if let Some(sequel_variant) = split_trailing_sequel_digit_variant(&folded) {
            push_unique(sequel_variant);
        }
    }

    queries
}

async fn search_tmdb_id(
    client: &TmdbClient,
    media_type: MediaType,
    title: &str,
    year: Option<i32>,
    embedded_id: Option<i32>,
) -> Option<i32> {
    if let Some(tid) = embedded_id {
        return Some(tid);
    }
    let query_variants = build_tmdb_search_queries(title);

    // Pass 1: Filtered search (`primary_release_year` / `first_air_date_year`) across query variants.
    for q in &query_variants {
        let hits = if media_type == MediaType::Movie {
            client.search_movie(q, year).await.unwrap_or_default()
        } else {
            client.search_tv(q, year).await.unwrap_or_default()
        };
        if let Some(tid) = select_best_tmdb_hit(&hits, title, year) {
            return Some(tid);
        }
    }

    // Pass 2: When a year was specified and Pass 1 missed (e.g. ±1 year festival vs. wide-release
    // splits or special-character tokenization differences), retry unfiltered while still strictly
    // gating accepted hits on title similarity and |Δyear| <= 1.
    if year.is_some() {
        for q in &query_variants {
            let fallback_hits = if media_type == MediaType::Movie {
                client.search_movie(q, None).await.unwrap_or_default()
            } else {
                client.search_tv(q, None).await.unwrap_or_default()
            };
            if let Some(tid) = select_best_tmdb_hit(&fallback_hits, title, year) {
                return Some(tid);
            }
        }
    }

    None
}

fn push_folded_latin(out: &mut String, ch: char) {
    match ch {
        'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'Ā' | 'Ă' | 'Ą' | 'à' | 'á' | 'â' | 'ã' | 'ä'
        | 'å' | 'ā' | 'ă' | 'ą' => out.push('a'),
        'È' | 'É' | 'Ê' | 'Ë' | 'Ē' | 'Ĕ' | 'Ė' | 'Ę' | 'Ě' | 'è' | 'é' | 'ê' | 'ë' | 'ē'
        | 'ĕ' | 'ė' | 'ę' | 'ě' => out.push('e'),
        'Ì' | 'Í' | 'Î' | 'Ï' | 'Ĩ' | 'Ī' | 'Ĭ' | 'Į' | 'İ' | 'ì' | 'í' | 'î' | 'ï' | 'ĩ'
        | 'ī' | 'ĭ' | 'į' | 'ı' => out.push('i'),
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' | 'Ō' | 'Ŏ' | 'Ő' | 'ò' | 'ó' | 'ô' | 'õ' | 'ö'
        | 'ø' | 'ō' | 'ŏ' | 'ő' => out.push('o'),
        'Ù' | 'Ú' | 'Û' | 'Ü' | 'Ũ' | 'Ū' | 'Ŭ' | 'Ů' | 'Ű' | 'Ų' | 'ù' | 'ú' | 'û' | 'ü'
        | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => out.push('u'),
        'Ñ' | 'Ń' | 'Ņ' | 'Ň' | 'ñ' | 'ń' | 'ņ' | 'ň' => out.push('n'),
        'Ç' | 'Ć' | 'Ĉ' | 'Ċ' | 'Č' | 'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => out.push('c'),
        'Ý' | 'Ŷ' | 'Ÿ' | 'ý' | 'ÿ' | 'ŷ' => out.push('y'),
        'Ł' | 'ł' => out.push('l'),
        'Đ' | 'Ď' | 'đ' | 'ď' | 'Ð' | 'ð' => out.push('d'),
        'Ź' | 'Ż' | 'Ž' | 'ź' | 'ż' | 'ž' => out.push('z'),
        'Ś' | 'Ŝ' | 'Ş' | 'Š' | 'Ș' | 'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => out.push('s'),
        'Ţ' | 'Ť' | 'Ŧ' | 'Ț' | 'ţ' | 'ť' | 'ŧ' | 'ț' => out.push('t'),
        'Ŕ' | 'Ŗ' | 'Ř' | 'ŕ' | 'ŗ' | 'ř' => out.push('r'),
        'Ğ' | 'Ĝ' | 'Ġ' | 'Ģ' | 'ğ' | 'ĝ' | 'ġ' | 'ģ' => out.push('g'),
        'Þ' | 'þ' => out.push_str("th"),
        'ß' => out.push_str("ss"),
        'Æ' | 'æ' => out.push_str("ae"),
        'Œ' | 'œ' => out.push_str("oe"),
        'ﬁ' => out.push_str("fi"),
        'ﬂ' => out.push_str("fl"),
        '\u{FF10}'..='\u{FF19}' => out.push(char::from(b'0' + (ch as u32 - 0xFF10) as u8)),
        '\u{FF21}'..='\u{FF3A}' => out.push(char::from(b'a' + (ch as u32 - 0xFF21) as u8)),
        '\u{FF41}'..='\u{FF5A}' => out.push(char::from(b'a' + (ch as u32 - 0xFF41) as u8)),
        _ => {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
}

fn superscript_or_fraction_ascii(ch: char) -> Option<&'static str> {
    match ch {
        '⁰' | '₀' => Some("0"),
        '¹' | '₁' => Some("1"),
        '²' | '₂' => Some("2"),
        '³' | '₃' => Some("3"),
        '⁴' | '₄' => Some("4"),
        '⁵' | '₅' => Some("5"),
        '⁶' | '₆' => Some("6"),
        '⁷' | '₇' => Some("7"),
        '⁸' | '₈' => Some("8"),
        '⁹' | '₉' => Some("9"),
        '½' => Some("1 2"),
        '¼' => Some("1 4"),
        '¾' => Some("3 4"),
        '⅓' => Some("1 3"),
        '⅔' => Some("2 3"),
        '⅛' => Some("1 8"),
        _ => None,
    }
}

pub(super) fn normalize_match_title(raw: &str) -> String {
    let mut buf = String::with_capacity(raw.len());
    let mut prev_space = true;
    for ch in raw.chars() {
        // Drop Unicode combining diacritical marks (macOS/SMB NFD filenames like `De\u{0301}ja\u{0300} Vu`)
        // without injecting spaces between base letters.
        if matches!(
            ch,
            '\u{0300}'..='\u{036F}'
                | '\u{1AB0}'..='\u{1AFF}'
                | '\u{1DC0}'..='\u{1DFF}'
                | '\u{20D0}'..='\u{20FF}'
                | '\u{FE20}'..='\u{FE2F}'
        ) {
            continue;
        }
        if let Some(ascii) = superscript_or_fraction_ascii(ch) {
            if !prev_space {
                buf.push(' ');
            }
            buf.push_str(ascii);
            buf.push(' ');
            prev_space = true;
            continue;
        }
        match ch {
            // Drop apostrophes & Unicode modifier-letter apostrophe lookalikes (which are Category `Lm`
            // and would otherwise be treated as letters by `char::is_alphanumeric`).
            '\'' | '\u{2019}' | '\u{2018}' | '`' | '\u{02BC}' | '\u{02BB}' | '\u{02B9}'
            | '\u{02C8}' | '\u{2032}' | '\u{FF07}' => {}
            // Treat Unicode colon lookalikes (including Radarr/Sonarr/FileBot `꞉` U+A789 and
            // `ː` U+02D0, both Category `Lm` where `is_alphanumeric()` is true) as separators.
            ':' | '\u{A789}' | '\u{02D0}' | '\u{02D1}' | '\u{02F8}' | '\u{2236}' | '\u{FF1A}'
            | '\u{FE30}' | '\u{FE55}' => {
                if !prev_space {
                    buf.push(' ');
                    prev_space = true;
                }
            }
            '&' => {
                if !prev_space {
                    buf.push(' ');
                }
                buf.push_str("and ");
                prev_space = true;
            }
            c if c.is_alphanumeric() => {
                push_folded_latin(&mut buf, c);
                prev_space = false;
            }
            _ => {
                if !prev_space {
                    buf.push(' ');
                    prev_space = true;
                }
            }
        }
    }
    buf.trim().to_string()
}

fn compact_alnum(norm: &str) -> String {
    norm.chars().filter(|c| !c.is_whitespace()).collect()
}

fn strip_leading_article(norm: &str) -> &str {
    for prefix in ["the ", "a ", "an "] {
        if let Some(rest) = norm.strip_prefix(prefix)
            && !rest.is_empty()
        {
            return rest;
        }
    }
    norm
}

fn normalize_roman_tokens(norm: &str) -> String {
    norm.split_whitespace()
        .map(|tok| match tok {
            "ii" => "2",
            "iii" => "3",
            "iv" => "4",
            "v" => "5",
            "vi" => "6",
            "vii" => "7",
            "viii" => "8",
            "ix" => "9",
            "x" => "10",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_title_stopword(tok: &str) -> bool {
    matches!(
        tok,
        "the" | "a" | "an" | "of" | "and" | "in" | "on" | "at" | "to" | "for"
    )
}

fn split_title_segments(raw: &str) -> Option<(&str, &str)> {
    raw.split_once(':')
        .or_else(|| raw.split_once('\u{A789}'))
        .or_else(|| raw.split_once('\u{02D0}'))
        .or_else(|| raw.split_once('\u{FF1A}'))
        .or_else(|| raw.split_once(" - "))
        .map(|(a, b)| (a.trim(), b.trim()))
        .filter(|(a, b)| !a.is_empty() && !b.is_empty())
}

fn title_match_tier(
    query_raw: &str,
    query_norm: &str,
    candidate_raw: &str,
    exact_year_matched: bool,
    has_target_year: bool,
) -> u8 {
    let cand_norm = normalize_match_title(candidate_raw);
    if query_norm.is_empty() || cand_norm.is_empty() {
        return 0;
    }
    if query_norm == cand_norm {
        return 4;
    }

    let q_no_art = strip_leading_article(query_norm);
    let c_no_art = strip_leading_article(&cand_norm);
    if q_no_art == c_no_art {
        return 3;
    }

    if normalize_roman_tokens(q_no_art) == normalize_roman_tokens(c_no_art) {
        return 3;
    }

    // Space-collapsed alphanumeric match handles filesystem-sanitized punctuation/spacing
    // (`310 to Yuma` == `3:10 to Yuma`, `Alien3` == `Alien³`, `WALLE` == `WALL·E`, `Spiderman` == `Spider-Man`)
    // without allowing partial matches (`Home` != `Home Alone`).
    if compact_alnum(q_no_art) == compact_alnum(c_no_art) {
        return 3;
    }

    // Subtitle / main-title segment match (only when year matches exactly) so
    // `Borat (2006)` matches `Borat: Cultural Learnings... (2006)` and
    // `The Fellowship of the Ring (2001)` matches `The Lord of the Rings: The Fellowship of the Ring (2001)`,
    // while `The Ring (2002)` never matches `The Lord of the Rings: The Two Towers (2002)`.
    if exact_year_matched {
        if let Some((before, after)) = split_title_segments(candidate_raw) {
            let before_norm = normalize_match_title(before);
            let after_norm = normalize_match_title(after);
            if !before_norm.is_empty() && strip_leading_article(&before_norm) == q_no_art {
                return 2;
            }
            if !after_norm.is_empty()
                && q_no_art.split_whitespace().count() >= 2
                && strip_leading_article(&after_norm) == q_no_art
            {
                return 2;
            }
        }
        if let Some((q_before, _)) = split_title_segments(query_raw) {
            let qb_norm = normalize_match_title(q_before);
            if !qb_norm.is_empty()
                && qb_norm.split_whitespace().count() >= 2
                && strip_leading_article(&qb_norm) == c_no_art
            {
                return 2;
            }
        }
    }

    // Fuzzy token overlap for minor title wording differences:
    // - Never allow single-word queries (`Home`, `Gold`, `Ring`) to fuzzy-match multi-word titles (`Home Alone`).
    // - When a target year was parsed from the filename/folder, require exact year match.
    if has_target_year && !exact_year_matched {
        return 0;
    }
    let q_tokens: Vec<&str> = q_no_art.split_whitespace().collect();
    let c_tokens: Vec<&str> = c_no_art.split_whitespace().collect();
    if q_tokens.len() < 2 || c_tokens.len() < 2 {
        return 0;
    }

    let mut c_counts: HashMap<&str, usize> = HashMap::new();
    for &tok in &c_tokens {
        *c_counts.entry(tok).or_insert(0) += 1;
    }
    let mut common = 0usize;
    let mut meaningful_common = 0usize;
    for &tok in &q_tokens {
        if let Some(rem) = c_counts.get_mut(tok)
            && *rem > 0
        {
            *rem -= 1;
            common += 1;
            if !is_title_stopword(tok) {
                meaningful_common += 1;
            }
        }
    }

    // Dice coefficient >= 0.75 (`2 * common / (len_q + len_c) >= 3/4` => `common * 8 >= (len_q + len_c) * 3`)
    if meaningful_common >= 2 && common.saturating_mul(8) >= (q_tokens.len() + c_tokens.len()) * 3 {
        return 1;
    }

    0
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct TmdbHitScore {
    year_rank: u8,
    title_tier: u8,
    order: std::cmp::Reverse<usize>,
}

pub(super) fn select_best_tmdb_hit(
    hits: &[TmdbSearchResult],
    query_title: &str,
    target_year: Option<i32>,
) -> Option<i32> {
    let query_norm = normalize_match_title(query_title);
    if query_norm.is_empty() {
        return None;
    }

    let mut best: Option<(TmdbHitScore, i32)> = None;

    for (idx, hit) in hits.iter().enumerate() {
        // Year gate & rank:
        // - When a release year is known, reject hits more than 1 year away so remakes /
        //   same-name movies (`Gold (2016)` vs `Gold (2022)`) and unrelated popular hits
        //   (`Home (2014)` vs `Home Alone (1990)`) can never collide into versions.
        let (year_rank, exact_year_matched) = match (target_year, hit.year) {
            (Some(want), Some(got)) => {
                let diff = (got - want).abs();
                if diff == 0 {
                    (3u8, true)
                } else if diff == 1 {
                    (2u8, false)
                } else {
                    continue;
                }
            }
            (Some(_), None) => (1u8, false),
            (None, _) => (2u8, false),
        };

        let mut tier = title_match_tier(
            query_title,
            &query_norm,
            &hit.title,
            exact_year_matched,
            target_year.is_some(),
        );
        if let Some(ref orig) = hit.original_title {
            tier = tier.max(title_match_tier(
                query_title,
                &query_norm,
                orig,
                exact_year_matched,
                target_year.is_some(),
            ));
        }

        // If target year is specified and hit has no year, require exact/article-exact title.
        if target_year.is_some() && hit.year.is_none() && tier < 3 {
            continue;
        }
        if tier == 0 {
            continue;
        }

        // Rank by: exact/near year match > title match tier > TMDB result order.
        let score = TmdbHitScore {
            year_rank,
            title_tier: tier,
            order: std::cmp::Reverse(idx),
        };
        if best.as_ref().is_none_or(|(best_score, _)| score > *best_score) {
            best = Some((score, hit.tmdb_id));
        }
    }

    best.map(|(_, tid)| tid)
}

fn merge_target_scan_report(report: &mut LibraryScanReport, target_report: TargetScanReport) {
    report.targets_scanned += 1;
    report.files_scanned += target_report.files_scanned;
    report.files_added += target_report.files_added;
    report.files_updated += target_report.files_updated;
    report.files_unchanged += target_report.files_unchanged;
    report.files_probed += target_report.files_probed;
    report.files_pruned += target_report.files_pruned;
    for unmapped in target_report.unmapped_video_files {
        report.warnings.push(format!(
            "Unmapped video file in target {}: {}",
            target_report.target_id, unmapped
        ));
    }
}

fn parse_candidate_hints(candidate: &DiscoveredCandidate) -> CandidateHints {
    let leaf_name = candidate
        .folder_rel
        .rsplit('/')
        .next()
        .unwrap_or(&candidate.folder_rel);
    let parent_name = candidate
        .folder_rel
        .rsplit_once('/')
        .map(|(dir, _)| dir.rsplit('/').next().unwrap_or(dir));
    let parsed = parse_release_name(leaf_name);
    let parent_parsed = parent_name.map(parse_release_name);
    let fallback_title = if !parsed.title.trim().is_empty() {
        parsed.title.clone()
    } else if let Some(pt) = parent_parsed
        .as_ref()
        .map(|p| p.title.trim())
        .filter(|t| !t.is_empty())
    {
        pt.to_string()
    } else {
        candidate
            .files
            .first()
            .map(|f| f.parsed_title.clone())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| leaf_name.to_string())
    };
    let fallback_year = parsed
        .year
        .or_else(|| candidate.files.first().and_then(|f| f.parsed_year))
        .or_else(|| parent_parsed.as_ref().and_then(|p| p.year));
    let embedded_tmdb_id = extract_embedded_tmdb_id(leaf_name)
        .or_else(|| parent_name.and_then(extract_embedded_tmdb_id))
        .or_else(|| {
            candidate
                .files
                .first()
                .and_then(|f| extract_embedded_tmdb_id(&f.relative_path))
        });
    let effective_edition = parsed
        .edition
        .clone()
        .or_else(|| parent_parsed.as_ref().and_then(|p| p.edition.clone()));
    let effective_resolution = parsed.resolution.clone().or_else(|| {
        candidate
            .files
            .first()
            .and_then(|f| {
                let f_leaf = f.relative_path.rsplit('/').next().unwrap_or(&f.relative_path);
                parse_release_name(f_leaf).resolution
            })
            .or_else(|| parent_parsed.as_ref().and_then(|p| p.resolution.clone()))
    });

    CandidateHints {
        leaf_name: leaf_name.to_string(),
        fallback_title,
        fallback_year,
        embedded_tmdb_id,
        effective_edition,
        effective_resolution,
    }
}

#[cfg(test)]
mod tmdb_matching_tests {
    use super::select_best_tmdb_hit;
    use marquee_integrations::metadata::TmdbSearchResult;

    fn hit(tmdb_id: i32, title: &str, year: Option<i32>) -> TmdbSearchResult {
        TmdbSearchResult {
            tmdb_id,
            title: title.to_string(),
            original_title: None,
            year,
            overview: None,
            poster_url: None,
            backdrop_url: None,
            vote_average: None,
        }
    }

    #[test]
    fn distinguishes_same_title_different_year_movies() {
        let hits = vec![hit(334524, "Gold", Some(2016)), hit(760926, "Gold", Some(2022))];
        assert_eq!(select_best_tmdb_hit(&hits, "Gold", Some(2016)), Some(334524));
        assert_eq!(select_best_tmdb_hit(&hits, "Gold", Some(2022)), Some(760926));

        // Never fall back to a movie 6 years away when the requested year is missing.
        let only_2016 = vec![hit(334524, "Gold", Some(2016))];
        assert_eq!(select_best_tmdb_hit(&only_2016, "Gold", Some(2022)), None);
    }

    #[test]
    fn never_groups_home_2014_with_home_alone_1990() {
        let hits = vec![
            hit(771, "Home Alone", Some(1990)),
            hit(772, "Home Alone 2: Lost in New York", Some(1992)),
        ];
        assert_eq!(select_best_tmdb_hit(&hits, "Home", Some(2014)), None);
        // Even if a movie named "Home Alone" came out in 2014, a 1-word query "Home" must not fuzzy-match it.
        let same_year_wrong_title = vec![hit(999999, "Home Alone", Some(2014))];
        assert_eq!(
            select_best_tmdb_hit(&same_year_wrong_title, "Home", Some(2014)),
            None
        );

        let with_exact = vec![
            hit(771, "Home Alone", Some(1990)),
            hit(228161, "Home", Some(2015)),
            hit(280000, "Home", Some(2014)),
        ];
        assert_eq!(
            select_best_tmdb_hit(&with_exact, "Home", Some(2014)),
            Some(280000)
        );
        assert_eq!(
            select_best_tmdb_hit(&with_exact, "Home Alone", Some(1990)),
            Some(771)
        );
    }

    #[test]
    fn never_groups_the_ring_with_lord_of_the_rings() {
        let hits = vec![
            hit(121, "The Lord of the Rings: The Two Towers", Some(2002)),
            hit(565, "The Ring", Some(2002)),
        ];
        assert_eq!(select_best_tmdb_hit(&hits, "The Ring", Some(2002)), Some(565));
        assert_eq!(
            select_best_tmdb_hit(&hits, "The Lord of the Rings - The Two Towers", Some(2002)),
            Some(121)
        );

        // If TMDB only returns LOTR for a "The Ring" query, reject instead of merging.
        let only_lotr = vec![hit(121, "The Lord of the Rings: The Two Towers", Some(2002))];
        assert_eq!(select_best_tmdb_hit(&only_lotr, "The Ring", Some(2002)), None);

        // Reverse: LOTR must never match The Ring when LOTR is absent.
        let only_ring = vec![hit(565, "The Ring", Some(2002))];
        assert_eq!(
            select_best_tmdb_hit(&only_ring, "The Lord of the Rings: The Two Towers", Some(2002)),
            None
        );
    }

    #[test]
    fn supports_valid_subtitles_roman_numerals_diacritics_original_title_and_off_by_one_year() {
        let lotr = vec![hit(
            120,
            "The Lord of the Rings: The Fellowship of the Ring",
            Some(2001),
        )];
        assert_eq!(
            select_best_tmdb_hit(&lotr, "The Fellowship of the Ring", Some(2001)),
            Some(120)
        );

        let borat = vec![hit(
            496,
            "Borat: Cultural Learnings of America for Make Benefit Glorious Nation of Kazakhstan",
            Some(2006),
        )];
        assert_eq!(select_best_tmdb_hit(&borat, "Borat", Some(2006)), Some(496));

        let mi3 = vec![hit(956, "Mission: Impossible III", Some(2006))];
        assert_eq!(
            select_best_tmdb_hit(&mi3, "Mission Impossible 3", Some(2006)),
            Some(956)
        );

        let amelie = vec![hit(194, "Amélie", Some(2001))];
        assert_eq!(select_best_tmdb_hit(&amelie, "Amelie", Some(2001)), Some(194));

        let mut ringu = hit(2671, "The Ring", Some(1998));
        ringu.original_title = Some("Ringu".to_string());
        assert_eq!(
            select_best_tmdb_hit(&[ringu], "Ringu", Some(1998)),
            Some(2671)
        );

        // ±1 year tolerance for festival vs wide theatrical release (Dec 2016 vs Jan 2017)
        let gold_split = vec![hit(334524, "Gold", Some(2016)), hit(760926, "Gold", Some(2022))];
        assert_eq!(
            select_best_tmdb_hit(&gold_split, "Gold", Some(2017)),
            Some(334524)
        );
    }

    #[test]
    fn handles_special_characters_colons_superscripts_fractions_and_nfd_accents() {
        use super::build_tmdb_search_queries;
        use marquee_domain::parser::parse_release_name;

        // 3:10 to Yuma (sanitized colons: hyphen, space, stripped, Unicode modifier colons U+A789 & U+02D0, fullwidth U+FF1A)
        let yuma = vec![hit(5176, "3:10 to Yuma", Some(2007))];
        for disk_name in [
            "3:10 to Yuma (2007)",
            "3-10 to Yuma (2007)",
            "3 10 to Yuma (2007)",
            "310 to Yuma (2007)",
            "3.10.to.Yuma.2007.1080p.BluRay.mkv",
            "3\u{A789}10 to Yuma (2007)",
            "3\u{02D0}10 to Yuma (2007)",
            "3\u{FF1A}10 to Yuma (2007)",
        ] {
            let parsed = parse_release_name(disk_name);
            assert_eq!(parsed.year, Some(2007), "year parse failed for {disk_name}");
            assert_eq!(
                select_best_tmdb_hit(&yuma, &parsed.title, parsed.year),
                Some(5176),
                "expected match for {disk_name} (parsed title: {:?})",
                parsed.title
            );
        }
        assert!(
            build_tmdb_search_queries("3-10 to Yuma")
                .iter()
                .any(|q| q == "3:10 to yuma")
        );
        assert!(
            build_tmdb_search_queries("310 to Yuma")
                .iter()
                .any(|q| q == "3:10 to yuma")
        );
        assert!(
            build_tmdb_search_queries("11-14")
                .iter()
                .any(|q| q == "11:14")
        );

        // Alien³ (superscript 3 vs ASCII 3 / attached 3 / caret 3)
        let alien3 = vec![hit(8077, "Alien³", Some(1992))];
        for disk_name in [
            "Alien³ (1992)",
            "Alien 3 (1992)",
            "Alien3 (1992)",
            "Alien^3 (1992)",
            "Alien³.1992.1080p.BluRay.mkv",
        ] {
            let parsed = parse_release_name(disk_name);
            assert_eq!(parsed.year, Some(1992), "year parse failed for {disk_name}");
            assert_eq!(
                select_best_tmdb_hit(&alien3, &parsed.title, parsed.year),
                Some(8077),
                "expected match for {disk_name} (parsed title: {:?})",
                parsed.title
            );
        }
        assert!(
            build_tmdb_search_queries("Alien³")
                .iter()
                .any(|q| q == "alien 3")
        );
        assert!(
            build_tmdb_search_queries("Alien3")
                .iter()
                .any(|q| q == "alien 3")
        );

        // Déjà Vu (NFC, macOS/SMB NFD decomposed combining accents, plain ASCII, dotted release)
        let deja_vu = vec![hit(7551, "Déjà Vu", Some(2006))];
        for disk_name in [
            "Déjà Vu (2006)",
            "De\u{0301}ja\u{0300} Vu (2006)",
            "Deja Vu (2006)",
            "Déjà.Vu.2006.1080p.BluRay.mkv",
        ] {
            let parsed = parse_release_name(disk_name);
            assert_eq!(parsed.year, Some(2006), "year parse failed for {disk_name:?}");
            assert_eq!(
                select_best_tmdb_hit(&deja_vu, &parsed.title, parsed.year),
                Some(7551),
                "expected match for {disk_name:?} (parsed title: {:?})",
                parsed.title
            );
        }
        assert!(
            build_tmdb_search_queries("De\u{0301}ja\u{0300} Vu")
                .iter()
                .any(|q| q == "deja vu")
        );

        // Middle dots, modifier apostrophes, & vulgar fractions (WALL·E, The Naked Gun 2½ / 33⅓, 8½)
        let walle = vec![hit(10681, "WALL·E", Some(2008))];
        assert_eq!(select_best_tmdb_hit(&walle, "WALL-E", Some(2008)), Some(10681));
        assert_eq!(select_best_tmdb_hit(&walle, "WALLE", Some(2008)), Some(10681));

        let naked_gun_2 = vec![hit(36597, "The Naked Gun 2½: The Smell of Fear", Some(1991))];
        assert_eq!(
            select_best_tmdb_hit(&naked_gun_2, "The Naked Gun 2 1-2", Some(1991)),
            Some(36597)
        );
        let naked_gun_3 = vec![hit(36593, "The Naked Gun 33⅓: The Final Insult", Some(1994))];
        assert_eq!(
            select_best_tmdb_hit(&naked_gun_3, "The Naked Gun 33 1-3", Some(1994)),
            Some(36593)
        );
        let eight_half = vec![hit(422, "8½", Some(1963))];
        assert_eq!(select_best_tmdb_hit(&eight_half, "8 1-2", Some(1963)), Some(422));

        // Unicode modifier apostrophe U+02BC (`Schindlerʼs List`)
        let schindler = vec![hit(424, "Schindler's List", Some(1993))];
        assert_eq!(
            select_best_tmdb_hit(&schindler, "Schindler\u{02BC}s List", Some(1993)),
            Some(424)
        );
    }
}
