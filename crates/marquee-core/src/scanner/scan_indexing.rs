//! Discovered-candidate indexing, TMDB match-and-upsert, and target profile/label refinement.
//!
//! Owns `index_discovered_candidate`, `match_and_upsert_discovered_{item,movie,series}`,
//! best-match simple-profile assignment, and target label refinement. Does *not* own full library
//! walk orchestration (`scanner::library_scan`) or title scoring (`scanner::tmdb_match`).
//! Invariant: fetches TV seasons concurrently (bounded 6-way semaphore) strictly outside DB write TXs.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::Utc;
use futures::future::join_all;
use marquee_db::entities::{libraries, media_files, media_items, version_targets};
use marquee_domain::parser::parse_release_name;
use marquee_domain::{
    EpisodeOrdering, ExternalIdProvider, LibraryId, MediaItemId, MediaType, QualityProfileId,
    ScanLabelMode, SeriesType, SourceKind, VersionTargetId,
};
use marquee_integrations::metadata::{TmdbClient, TvdbClient};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};
use tokio_util::sync::CancellationToken;

use crate::catalog::{
    UpsertAliasInput, UpsertEpisodeInput, UpsertMovieInput, UpsertSeasonInput, UpsertSeriesInput,
};
use crate::error::CoreError;
use crate::targets::{CreateVersionTargetInput, UpdateVersionTargetInput};

use super::ScannerService;
use super::discovery::{
    extract_embedded_tmdb_id, extract_embedded_tvdb_id, format_resolution_label,
};
use super::library_scan::{BestMatchContext, CandidateHints, LibraryScanContext};
use super::tmdb_match::{search_tmdb_id, search_tvdb_id};
use super::types::{DiscoveredCandidate, LibraryScanReport, ScanOptions, TargetScanReport};

const MAX_CONCURRENT_SCAN_SEASON_FETCHES: usize = 6;

impl ScannerService {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn index_discovered_candidate(
        &self,
        ctx: &LibraryScanContext,
        candidate: DiscoveredCandidate,
        hints: CandidateHints,
        tmdb_client: Option<&TmdbClient>,
        tvdb_client: Option<&TvdbClient>,
        opts: ScanOptions,
        cancel: &CancellationToken,
        report: &mut LibraryScanReport,
    ) -> Result<(), CoreError> {
        let upsert_outcome = self
            .match_and_upsert_discovered_item(
                ctx.media_type,
                ctx.default_episode_ordering,
                &hints.fallback_title,
                hints.fallback_year,
                hints.embedded_tmdb_id,
                hints.embedded_tvdb_id,
                tmdb_client,
                tvdb_client,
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
        let existing_target_id: Option<i64> = {
            let conn = self.db.read().conn();
            version_targets::Entity::find()
                .select_only()
                .column(version_targets::Column::Id)
                .filter(version_targets::Column::RootFolderId.eq(candidate.root_folder_id.as_i64()))
                .filter(version_targets::Column::FolderPath.eq(&candidate.folder_rel))
                .into_tuple()
                .one(conn)
                .await?
        };
        if let Some(existing_id) = existing_target_id {
            if let Ok(target_report) = self
                .scan_target(VersionTargetId::new(existing_id), opts, cancel.clone())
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
                monitor_new_items: marquee_domain::MonitorNewItems::All,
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
            library
                .default_quality_profile_id
                .map(QualityProfileId::new),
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
                && let Ok(editions) = media_files::Entity::find()
                    .select_only()
                    .column(media_files::Column::Edition)
                    .filter(media_files::Column::VersionTargetId.eq(target_id.as_i64()))
                    .filter(media_files::Column::Edition.is_not_null())
                    .into_tuple::<Option<String>>()
                    .all(conn)
                    .await
            {
                ed = editions.into_iter().flatten().next();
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
        let existing_labels: Vec<String> = {
            let conn = self.db.read().conn();
            let mut q = version_targets::Entity::find()
                .select_only()
                .column(version_targets::Column::Label)
                .filter(version_targets::Column::MediaItemId.eq(media_item_id.as_i64()))
                .filter(version_targets::Column::LibraryId.eq(library_id.as_i64()));
            if let Some(ex_id) = exclude_target_id {
                q = q.filter(version_targets::Column::Id.ne(ex_id.as_i64()));
            }
            q.into_tuple().all(conn).await?
        };
        let has_existing = !existing_labels.is_empty();
        let used: HashSet<String> = existing_labels
            .into_iter()
            .map(|l| l.to_ascii_lowercase())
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
            .or((mode == ScanLabelMode::Custom)
                .then_some(clean_custom)
                .flatten())
            .or(res_label)
            .or(
                (mode == ScanLabelMode::LibraryName && !clean_library.is_empty())
                    .then_some(clean_library),
            )
            .unwrap_or("Default");
        for idx in 2..=999 {
            let candidate = format!("{base} #{idx}");
            if !used.contains(&candidate.to_ascii_lowercase()) {
                return Ok(candidate);
            }
        }
        Ok(format!("{base} ({})", Utc::now().timestamp()))
    }

    #[allow(clippy::too_many_arguments)]
    async fn match_and_upsert_discovered_item(
        &self,
        media_type: MediaType,
        default_episode_ordering: EpisodeOrdering,
        fallback_title: &str,
        fallback_year: Option<i32>,
        embedded_tmdb_id: Option<i32>,
        embedded_tvdb_id: Option<i32>,
        tmdb: Option<&TmdbClient>,
        tvdb: Option<&TvdbClient>,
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
                default_episode_ordering,
                fallback_title,
                fallback_year,
                embedded_tmdb_id,
                embedded_tvdb_id,
                tmdb,
                tvdb,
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
        if let Some(client) = tmdb {
            let searched_tid = match search_tmdb_id(
                client,
                MediaType::Movie,
                fallback_title,
                fallback_year,
                embedded_tmdb_id,
            )
            .await
            {
                Ok(tid) => tid,
                Err(err) => {
                    tracing::warn!(
                        title = %fallback_title,
                        error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                        "failed searching TMDB for movie during scan; creating unmatched item"
                    );
                    None
                }
            };
            if let Some(tid) = searched_tid {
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
                        let mut external_ids =
                            vec![(ExternalIdProvider::TmdbMovie, details.tmdb_id.to_string())];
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

    #[allow(clippy::too_many_arguments)]
    async fn match_and_upsert_discovered_series(
        &self,
        media_type: MediaType,
        default_episode_ordering: EpisodeOrdering,
        fallback_title: &str,
        fallback_year: Option<i32>,
        embedded_tmdb_id: Option<i32>,
        embedded_tvdb_id: Option<i32>,
        tmdb: Option<&TmdbClient>,
        tvdb: Option<&TvdbClient>,
        excluded_tmdb_ids: &HashSet<i32>,
    ) -> Result<Option<(MediaItemId, bool)>, CoreError> {
        let series_type = if media_type == MediaType::Anime {
            SeriesType::Anime
        } else {
            SeriesType::Standard
        };

        // 1. TVDB-first matching for Series/Anime whenever TVDB is available — UNLESS the folder
        // explicitly embeds `{tmdb-...}` without `{tvdb-...}` (honor explicit TMDB tags rather than
        // fuzzy-searching TVDB and risking cross-wiring).
        let skip_fuzzy_tvdb_for_explicit_tmdb =
            embedded_tvdb_id.is_none() && embedded_tmdb_id.is_some();
        if !skip_fuzzy_tvdb_for_explicit_tmdb && let Some(tvdb_client) = tvdb {
            let searched_tvdb_id = match search_tvdb_id(
                tvdb_client,
                fallback_title,
                fallback_year,
                embedded_tvdb_id,
            )
            .await
            {
                Ok(id) => id,
                Err(err) => {
                    tracing::warn!(
                        title = %fallback_title,
                        error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                        "failed searching TVDB for series during scan; falling back"
                    );
                    None
                }
            };
            if let Some(tvdb_id) = searched_tvdb_id {
                match tvdb_client.series_extended(tvdb_id).await {
                    Ok(Some(ext)) => {
                        if let Some(tid) = ext.tmdb_id
                            && excluded_tmdb_ids.contains(&tid)
                        {
                            tracing::info!(
                                title = %fallback_title,
                                tvdb_id,
                                tmdb_id = tid,
                                "skipping excluded series during library scan"
                            );
                            return Ok(None);
                        }
                        let effective_ordering = match default_episode_ordering {
                            EpisodeOrdering::Absolute => EpisodeOrdering::Absolute,
                            EpisodeOrdering::TmdbAired if tmdb.is_some() => {
                                EpisodeOrdering::TmdbAired
                            }
                            _ => EpisodeOrdering::TvdbAired,
                        };
                        let season_type = if effective_ordering == EpisodeOrdering::Absolute {
                            "absolute"
                        } else {
                            "default"
                        };
                        let lang = tvdb_client.preferences().preferred_tvdb_episode_lang();
                        let mut tvdb_eps_ok = false;
                        let mut tvdb_eps = match tvdb_client
                            .series_episodes_in_language(tvdb_id, season_type, lang)
                            .await
                        {
                            Ok(eps) => {
                                tvdb_eps_ok = true;
                                eps
                            }
                            Err(err) => {
                                tracing::warn!(
                                    title = %fallback_title,
                                    tvdb_id,
                                    error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                                    "failed fetching TVDB episodes during library scan"
                                );
                                Vec::new()
                            }
                        };
                        if tvdb_eps.is_empty()
                            && season_type == "absolute"
                            && let Ok(fallback_eps) = tvdb_client
                                .series_episodes_in_language(tvdb_id, "default", lang)
                                .await
                        {
                            tvdb_eps_ok = true;
                            tvdb_eps = fallback_eps;
                        }
                        let season_meta: HashMap<i32, &_> =
                            ext.seasons.iter().map(|s| (s.season_number, s)).collect();
                        let mut grouped: BTreeMap<i32, Vec<UpsertEpisodeInput>> = BTreeMap::new();
                        for ep in tvdb_eps {
                            grouped
                                .entry(ep.season_number)
                                .or_default()
                                .push(UpsertEpisodeInput {
                                    episode_number: ep.episode_number,
                                    absolute_number: ep.absolute_number,
                                    scene_season_number: None,
                                    scene_episode_number: None,
                                    scene_absolute_number: None,
                                    title: ep.title,
                                    overview: ep.overview,
                                    air_date: ep.air_date,
                                    air_timestamp: None,
                                    runtime_mins: ep.runtime_mins,
                                });
                        }
                        let seasons_input: Vec<UpsertSeasonInput> = grouped
                            .into_iter()
                            .map(|(snum, eps)| {
                                let meta = season_meta.get(&snum);
                                let air_date = eps.iter().find_map(|e| e.air_date.clone());
                                UpsertSeasonInput {
                                    season_number: snum,
                                    name: meta.and_then(|m| m.name.clone()),
                                    overview: None,
                                    poster_url: meta.and_then(|m| m.poster_url.clone()),
                                    air_date,
                                    episodes: eps,
                                }
                            })
                            .collect();

                        let mut external_ids =
                            vec![(ExternalIdProvider::Tvdb, ext.tvdb_id.to_string())];
                        if let Some(tid) = ext.tmdb_id {
                            external_ids.push((ExternalIdProvider::TmdbTv, tid.to_string()));
                        }
                        if let Some(ref imdb) = ext.imdb_id {
                            external_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
                        }
                        let aliases: Vec<UpsertAliasInput> = ext
                            .aliases
                            .into_iter()
                            .filter(|a| !a.eq_ignore_ascii_case(&ext.name))
                            .map(|alias| UpsertAliasInput {
                                alias,
                                language: None,
                                source: "tvdb".to_string(),
                            })
                            .collect();

                        let title = if ext.name.trim().is_empty() {
                            fallback_title.to_string()
                        } else {
                            ext.name
                        };
                        let item = self
                            .catalog
                            .upsert_series(UpsertSeriesInput {
                                media_type,
                                title,
                                year: ext.year.or(fallback_year),
                                overview: ext.overview,
                                status: ext.status,
                                poster_url: ext.poster_url,
                                backdrop_url: ext.backdrop_url,
                                runtime_mins: ext.runtime_mins,
                                content_rating: ext.content_rating,
                                original_language: ext.original_language,
                                series_type,
                                broadcast_type: None,
                                network_name: ext.network_name,
                                episode_ordering: effective_ordering,
                                tmdb_episode_group_id: None,
                                external_ids,
                                aliases,
                                genres: ext.genres,
                                synced_now: tvdb_eps_ok && !seasons_input.is_empty(),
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
                    Ok(None) => {}
                    Err(err) => {
                        tracing::warn!(
                            title = %fallback_title,
                            tvdb_id,
                            error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                            "failed fetching TVDB series details during scan; falling back"
                        );
                    }
                }
            }
        }

        if let Some(client) = tmdb {
            let searched_tid = match search_tmdb_id(
                client,
                media_type,
                fallback_title,
                fallback_year,
                embedded_tmdb_id,
            )
            .await
            {
                Ok(tid) => tid,
                Err(err) => {
                    tracing::warn!(
                        title = %fallback_title,
                        error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                        "failed searching TMDB for series during scan; creating unmatched item"
                    );
                    None
                }
            };
            if let Some(tid) = searched_tid {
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
                        // Fetch season episodes concurrently (bounded semaphore) outside any DB transaction.
                        let semaphore =
                            tokio::sync::Semaphore::new(MAX_CONCURRENT_SCAN_SEASON_FETCHES);
                        let seasons_input: Vec<UpsertSeasonInput> =
                        join_all(details.seasons.iter().map(|s| {
                            let sem = &semaphore;
                            async move {
                                let _permit = sem.acquire().await.ok();
                                let eps =
                                    match client.tv_season_episodes(tid, s.season_number).await {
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
                                UpsertSeasonInput {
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
                                }
                            }
                        }))
                        .await;

                        let mut external_ids =
                            vec![(ExternalIdProvider::TmdbTv, details.tmdb_id.to_string())];
                        if let Some(tvdb) = details.tvdb_id {
                            external_ids.push((ExternalIdProvider::Tvdb, tvdb.to_string()));
                        }
                        if let Some(ref imdb) = details.imdb_id {
                            external_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
                        }
                        let mut aliases = Vec::new();
                        if let Some(orig) =
                            details.original_name.as_deref().map(str::trim).filter(|s| {
                                !s.is_empty() && !s.eq_ignore_ascii_case(&details.title)
                            })
                        {
                            aliases.push(UpsertAliasInput {
                                alias: orig.to_string(),
                                language: details.original_language.clone(),
                                source: "tmdb".to_string(),
                            });
                        }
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
                                episode_ordering: default_episode_ordering,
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

pub(super) fn merge_target_scan_report(
    report: &mut LibraryScanReport,
    target_report: TargetScanReport,
) {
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

pub(super) fn parse_candidate_hints(candidate: &DiscoveredCandidate) -> CandidateHints {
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
    let embedded_tvdb_id = extract_embedded_tvdb_id(leaf_name)
        .or_else(|| parent_name.and_then(extract_embedded_tvdb_id))
        .or_else(|| {
            candidate
                .files
                .first()
                .and_then(|f| extract_embedded_tvdb_id(&f.relative_path))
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
                let f_leaf = f
                    .relative_path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&f.relative_path);
                parse_release_name(f_leaf).resolution
            })
            .or_else(|| parent_parsed.as_ref().and_then(|p| p.resolution.clone()))
    });

    CandidateHints {
        leaf_name: leaf_name.to_string(),
        fallback_title,
        fallback_year,
        embedded_tmdb_id,
        embedded_tvdb_id,
        effective_edition,
        effective_resolution,
    }
}
