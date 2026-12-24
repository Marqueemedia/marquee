//! Full-library disk scan orchestration, candidate discovery, and mass-prune safety guards.
//!
//! Owns `scan_library_with_progress`, `LibraryScanContext`, owned-directory resolution,
//! unmounted-NAS / mass-prune circuit breakers, and rematch checks. Does *not* own individual
//! candidate indexing/TMDB upsert (`scanner::scan_indexing`) or title matching (`scanner::tmdb_match`).
//! Invariant: never holds DB write transactions across filesystem walking, `ffprobe`, or TMDB HTTP calls.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Instant;

use marquee_db::entities::{
    import_exclusions, libraries, media_external_ids, media_files, root_folders, version_targets,
};
use marquee_domain::parser::parse_release_name;
use marquee_domain::quality::{CompiledRuleset, QualityProfile};
use marquee_domain::{
    EpisodeOrdering, ExternalIdProvider, LibraryId, MediaItemId, MediaType, MinimumAvailability,
    MonitorPreset, QualityProfileId, RootFolderId, ScanLabelMode, ScanProfileMode, VersionTargetId,
};
use marquee_integrations::metadata::{TmdbClient, TvdbClient};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use tokio_util::sync::CancellationToken;

use crate::error::CoreError;
use crate::jobs::JobContext;
use crate::media_fs::{load_media_management_config, resolve_target_dir};

use super::discovery::{
    discover_unmatched_files, extract_embedded_tmdb_id, extract_embedded_tvdb_id,
    group_discovered_candidates,
};
use super::scan_indexing::{merge_target_scan_report, parse_candidate_hints};
use super::tmdb_match::{search_tmdb_id, search_tvdb_id};
use super::types::{DiscoveredCandidate, LibraryScanReport, ScanOptions};
use super::{MAX_UNMATCHED_FILES, SCAN_DB_BATCH_CHUNK, ScannerService};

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
    pub(super) media_type: MediaType,
    pub(super) scan_label_mode: ScanLabelMode,
    pub(super) default_monitor_preset: MonitorPreset,
    pub(super) default_min_avail: MinimumAvailability,
    pub(super) default_episode_ordering: EpisodeOrdering,
    pub(super) resolved_scan_profile_id: Option<QualityProfileId>,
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
        let scan_started = Instant::now();
        let ctx = self.load_library_scan_context(library_id).await?;
        let cfg = load_media_management_config(&self.config_store).await?;
        let tmdb_client = self.settings.tmdb_client().await.ok();
        let tvdb_client = if ctx.media_type != MediaType::Movie {
            self.settings.tvdb_client().await.ok()
        } else {
            None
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
        let owned_dirs = resolve_owned_target_dirs(&all_root_folders, &all_target_folders).await?;
        let recycle_bin = cfg.recycle_bin_path.as_deref().map(PathBuf::from);
        let discovered_candidates =
            discover_library_candidates(&ctx, owned_dirs, recycle_bin, &cancel, &mut report)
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
        let matched_items =
            if (tmdb_client.is_some() || tvdb_client.is_some()) && !ctx.targets.is_empty() {
                self.load_matched_item_ids(&ctx.targets, ctx.media_type)
                    .await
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
            if tmdb_client.is_some() || tvdb_client.is_some() {
                self.maybe_rematch_existing_target(
                    target,
                    ctx.media_type,
                    tmdb_client.as_ref(),
                    tvdb_client.as_ref(),
                    &ctx.excluded_tmdb_ids,
                    &matched_items,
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
                tvdb_client.as_ref(),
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
                .select_only()
                .column(import_exclusions::Column::TmdbId)
                .filter(import_exclusions::Column::MediaType.eq(&library.media_type))
                .into_tuple::<i32>()
                .all(conn)
                .await
                .unwrap_or_default()
                .into_iter()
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

        Ok(LibraryScanContext {
            library,
            root_folders,
            targets,
            excluded_tmdb_ids,
            media_type,
            scan_label_mode,
            default_monitor_preset,
            default_min_avail,
            default_episode_ordering,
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

    async fn load_matched_item_ids(
        &self,
        targets: &[version_targets::Model],
        media_type: MediaType,
    ) -> HashSet<i64> {
        let item_ids: Vec<i64> = targets
            .iter()
            .map(|t| t.media_item_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let providers: Vec<&str> = if media_type == MediaType::Movie {
            vec![ExternalIdProvider::TmdbMovie.as_str()]
        } else {
            vec![
                ExternalIdProvider::TmdbTv.as_str(),
                ExternalIdProvider::Tvdb.as_str(),
            ]
        };
        let conn = self.db.read().conn();
        let mut matched = HashSet::new();
        for chunk in item_ids.chunks(500) {
            if let Ok(rows) = media_external_ids::Entity::find()
                .select_only()
                .column(media_external_ids::Column::MediaItemId)
                .filter(media_external_ids::Column::MediaItemId.is_in(chunk.to_vec()))
                .filter(media_external_ids::Column::Provider.is_in(providers.clone()))
                .into_tuple::<i64>()
                .all(conn)
                .await
            {
                matched.extend(rows);
            }
        }
        matched
    }

    #[allow(clippy::too_many_arguments)]
    async fn maybe_rematch_existing_target(
        &self,
        target: &version_targets::Model,
        media_type: MediaType,
        tmdb_client: Option<&TmdbClient>,
        tvdb_client: Option<&TvdbClient>,
        excluded_tmdb_ids: &HashSet<i32>,
        matched_items: &HashSet<i64>,
        attempted_rematch_items: &mut HashSet<i64>,
        report: &mut LibraryScanReport,
    ) {
        if matched_items.contains(&target.media_item_id)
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
        let embedded_tvdb = extract_embedded_tvdb_id(leaf_name)
            .or_else(|| parent_name.and_then(extract_embedded_tvdb_id));
        let embedded_tmdb = extract_embedded_tmdb_id(leaf_name)
            .or_else(|| parent_name.and_then(extract_embedded_tmdb_id));

        // Prefer TVDB for Series/Anime when configured (unless an explicit `{tmdb-...}` folder tag
        // was provided without `{tvdb-...}`). Use the non-rescan rematch variant because this
        // scanner is already scanning the target inline.
        let skip_fuzzy_tvdb = embedded_tvdb.is_none() && embedded_tmdb.is_some();
        if !skip_fuzzy_tvdb
            && media_type != MediaType::Movie
            && let Some(tvdb) = tvdb_client
        {
            match search_tvdb_id(tvdb, title_hint, year_hint, embedded_tvdb).await {
                Ok(Some(tvdb_id)) => match self
                    .catalog
                    .rematch_media_item_by_external_id_without_rescan(
                        MediaItemId::new(target.media_item_id),
                        None,
                        Some(tvdb_id),
                        true,
                        Some(&self.quality),
                        &self.settings,
                    )
                    .await
                {
                    Ok(updated) => {
                        report.tmdb_matched += 1;
                        tracing::info!(
                            media_item_id = %updated.id,
                            original_media_item_id = target.media_item_id,
                            merged = updated.id.as_i64() != target.media_item_id,
                            tvdb_id,
                            folder = %target.folder_path,
                            "auto-matched previously unmatched series via TVDB"
                        );
                        return;
                    }
                    Err(err) => {
                        tracing::debug!(
                            media_item_id = target.media_item_id,
                            tvdb_id,
                            error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                            "skipping TVDB auto-rematch for existing item"
                        );
                    }
                },
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(
                        media_item_id = target.media_item_id,
                        title = %title_hint,
                        error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                        "TVDB search failed during existing-target rematch"
                    );
                }
            }
        }

        let Some(client) = tmdb_client else {
            return;
        };
        let matched_tid = match search_tmdb_id(
            client,
            media_type,
            title_hint,
            year_hint,
            embedded_tmdb,
        )
        .await
        {
            Ok(tid) => tid,
            Err(err) => {
                tracing::warn!(
                    media_item_id = target.media_item_id,
                    title = %title_hint,
                    error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                    "TMDB search failed during existing-target rematch"
                );
                None
            }
        };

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
}

async fn resolve_owned_target_dirs(
    rfs: &[(i64, String)],
    targets: &[(i64, String)],
) -> Result<HashSet<PathBuf>, CoreError> {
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
