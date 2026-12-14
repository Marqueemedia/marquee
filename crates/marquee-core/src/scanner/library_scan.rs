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
    MonitorPreset, QualityProfileId, RootFolderId, ScanProfileMode, SeriesType, SourceKind,
    VersionTargetId,
};
use marquee_integrations::metadata::TmdbClient;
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
        let parsed = parse_release_name(&target.folder_path);
        let title_hint = if !parsed.title.trim().is_empty() {
            parsed.title.as_str()
        } else {
            target.folder_path.as_str()
        };
        let embedded_id = extract_embedded_tmdb_id(&target.folder_path);
        let matched_tid =
            search_tmdb_id(client, media_type, title_hint, parsed.year, embedded_id).await;

        if let Some(tid) = matched_tid
            && !excluded_tmdb_ids.contains(&tid)
        {
            match self
                .catalog
                .refresh_metadata_with_settings(
                    MediaItemId::new(target.media_item_id),
                    client,
                    Some(tid),
                    Some(&self.quality),
                    Some(&self.settings),
                )
                .await
            {
                Ok(_) => {
                    report.tmdb_matched += 1;
                    tracing::info!(
                        media_item_id = target.media_item_id,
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
                hints.effective_edition.as_deref(),
                hints.effective_resolution.as_deref(),
                candidate.is_multi_version_sibling,
                &hints.leaf_name,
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
                edition: hints.effective_edition,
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

    async fn pick_target_label(
        &self,
        media_item_id: MediaItemId,
        library_id: LibraryId,
        edition: Option<&str>,
        resolution: Option<&str>,
        is_multi_version_sibling: bool,
        leaf_hint: &str,
    ) -> Result<String, CoreError> {
        let existing = {
            let conn = self.db.read().conn();
            version_targets::Entity::find()
                .filter(version_targets::Column::MediaItemId.eq(media_item_id.as_i64()))
                .filter(version_targets::Column::LibraryId.eq(library_id.as_i64()))
                .all(conn)
                .await?
        };
        let has_existing = !existing.is_empty();
        let used: HashSet<String> = existing
            .into_iter()
            .map(|t| t.label.to_ascii_lowercase())
            .collect();

        let clean_edition = edition.map(str::trim).filter(|s| !s.is_empty());
        let res_label = format_resolution_label(resolution);

        // Prefer descriptive Edition / Resolution labels when multi-version or when edition is explicit.
        let mut preferred_candidates: Vec<String> = Vec::new();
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

        for candidate in &preferred_candidates {
            if !used.contains(&candidate.to_ascii_lowercase()) {
                return Ok(candidate.clone());
            }
        }

        let clean_leaf: String = leaf_hint.chars().take(48).collect();
        if !clean_leaf.is_empty() && !used.contains(&clean_leaf.to_ascii_lowercase()) {
            return Ok(clean_leaf);
        }

        let base = clean_edition.or(res_label).unwrap_or("Default");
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
    if media_type == MediaType::Movie {
        let mut hits = client.search_movie(title, year).await.unwrap_or_default();
        if hits.is_empty() && year.is_some() {
            hits = client.search_movie(title, None).await.unwrap_or_default();
        }
        hits.into_iter().next().map(|h| h.tmdb_id)
    } else {
        let mut hits = client.search_tv(title, year).await.unwrap_or_default();
        if hits.is_empty() && year.is_some() {
            hits = client.search_tv(title, None).await.unwrap_or_default();
        }
        hits.into_iter().next().map(|h| h.tmdb_id)
    }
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
