//! Scheduled & on-demand `collection_sync` job handler for TMDB movie collections.
//!
//! Owns `CollectionSyncJobHandler` (discovery, refresh, and monitored auto-add sweeps).
//! Does *not* own collection CRUD/queries (`catalog::collections`) or movie metadata refreshes
//! (`catalog::refresh::movie`). Invariant: runs TMDB HTTP calls outside DB write transactions.

use std::collections::{BTreeSet, HashMap, HashSet};

use async_trait::async_trait;
use chrono::Utc;
use futures::future::join_all;
use marquee_db::entities::{
    collection_parts, collections, import_exclusions, libraries, root_folders, version_targets,
};
use marquee_domain::naming::{NamingContext, render_movie_folder};
use marquee_domain::{
    CollectionId, ExternalIdProvider, LibraryId, MediaType, MinimumAvailability, MonitorPreset,
    QualityProfileId, QueueClass, RootFolderId, RoutingMode, RoutingStage, SourceKind,
};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder};
use serde_json::{Value, json};

use super::movie_meets_minimum_availability;
use crate::acquisition::JOB_TARGET_SEARCH;
use crate::catalog::types::{UpsertAliasInput, UpsertMovieInput};
use crate::jobs::{EnqueueJobRequest, JobContext, JobHandler, target_search_dedup_key};
use crate::media_fs::load_media_management_config;
use crate::routing::EvaluateRoutingInput;
use crate::targets::CreateVersionTargetInput;

const COLLECTION_DISCOVERY_BATCH_SIZE: usize = 12;
const COLLECTION_DISCOVERY_CONCURRENCY: usize = 6;

/// Scheduled & on-demand job handler for `collection_sync` (discovers collections from
/// unchecked TMDB-matched movies, refreshes all TMDB movie collections & parts, and
/// runs monitored collection automation).
pub struct CollectionSyncJobHandler;

#[async_trait]
impl JobHandler for CollectionSyncJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let Ok(tmdb) = ctx.runtime.settings.tmdb_client().await else {
            return Ok(Some(json!({
                "skipped": true,
                "message": "Collection sync skipped (TMDB metadata is disabled or not configured)",
            })));
        };

        let existing_tmdb_ids: BTreeSet<i32> = ctx
            .runtime
            .catalog
            .list_all_collection_tmdb_ids()
            .await?
            .into_iter()
            .collect();
        let mut tmdb_ids_to_sync = existing_tmdb_ids.clone();

        // Phase 1: Discover collections ONLY from unchecked unlinked movies
        // (`collection_id IS NULL AND collection_checked_at IS NULL`), stamping
        // `collection_checked_at` after each successful probe so standalone movies are never
        // re-polled in subsequent runs.
        let unlinked_movies = ctx
            .runtime
            .catalog
            .list_unlinked_unchecked_movies()
            .await?;
        let discover_total = i32::try_from(unlinked_movies.len()).unwrap_or(i32::MAX);
        let mut discovered = 0usize;
        let mut checked = 0usize;

        for batch in unlinked_movies.chunks(COLLECTION_DISCOVERY_BATCH_SIZE) {
            if ctx.cancel.is_cancelled() {
                anyhow::bail!("Collection sync cancelled");
            }
            let cur = i32::try_from(checked).unwrap_or(i32::MAX);
            let _ = ctx
                .report_progress(
                    cur,
                    std::cmp::max(discover_total, 1),
                    Some(format!(
                        "Checking movies for TMDB collections ({checked}/{discover_total})"
                    )),
                )
                .await;

            let sem = tokio::sync::Semaphore::new(COLLECTION_DISCOVERY_CONCURRENCY);
            let results = join_all(batch.iter().copied().map(|(media_item_id, movie_tmdb_id)| {
                let sem = &sem;
                let tmdb = &tmdb;
                let cancel = &ctx.cancel;
                async move {
                    if cancel.is_cancelled() {
                        return None;
                    }
                    let Ok(_permit) = sem.acquire().await else {
                        return None;
                    };
                    if cancel.is_cancelled() {
                        return None;
                    }
                    match tmdb.movie_details(movie_tmdb_id).await {
                        Ok(details) => Some((media_item_id, details.collection_tmdb_id)),
                        Err(err) => {
                            tracing::debug!(
                                media_item_id = %media_item_id,
                                movie_tmdb_id,
                                error = %err,
                                "skipping movie during collection discovery"
                            );
                            None
                        }
                    }
                }
            }))
            .await;

            let mut checked_item_ids = Vec::with_capacity(batch.len());
            for (media_item_id, col_opt) in results.into_iter().flatten() {
                checked_item_ids.push(media_item_id);
                if let Some(col_tmdb_id) = col_opt
                    && tmdb_ids_to_sync.insert(col_tmdb_id)
                    && !existing_tmdb_ids.contains(&col_tmdb_id)
                {
                    discovered += 1;
                }
            }
            if !checked_item_ids.is_empty()
                && let Err(err) = ctx
                    .runtime
                    .catalog
                    .mark_movies_collection_checked(&checked_item_ids)
                    .await
            {
                tracing::warn!(
                    error = %err,
                    "failed stamping collection_checked_at after collection discovery batch"
                );
            }
            checked += batch.len();
        }

        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Collection sync cancelled");
        }

        if tmdb_ids_to_sync.is_empty() {
            return Ok(Some(json!({
                "discovered": 0,
                "synced": 0,
                "added_movies": 0,
                "searches_enqueued": 0,
                "failed": 0,
                "message": "No collections found for your movies",
            })));
        }

        // Phase 2: Sync each discovered & existing collection from TMDB.
        let total = i32::try_from(tmdb_ids_to_sync.len()).unwrap_or(i32::MAX);
        let mut synced = 0usize;
        let mut failed = 0usize;

        for (idx, col_tmdb_id) in tmdb_ids_to_sync.into_iter().enumerate() {
            if ctx.cancel.is_cancelled() {
                anyhow::bail!("Collection sync cancelled");
            }
            let cur = i32::try_from(idx).unwrap_or(i32::MAX);
            let _ = ctx
                .report_progress(
                    cur,
                    total,
                    Some(format!(
                        "Syncing collection {}/{total} (TMDB #{col_tmdb_id})",
                        idx + 1
                    )),
                )
                .await;

            match ctx
                .runtime
                .catalog
                .sync_collection_from_tmdb(&tmdb, col_tmdb_id)
                .await
            {
                Ok(_) => synced += 1,
                Err(err) => {
                    failed += 1;
                    tracing::warn!(
                        tmdb_id = col_tmdb_id,
                        error = %err,
                        "failed syncing collection from TMDB"
                    );
                }
            }
        }

        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Collection sync cancelled");
        }

        // Phase 3: Monitored Collection Automation — add qualifying missing parts, create
        // version targets with SourceKind::Collection, and optionally enqueue target_search.
        let media_cfg = load_media_management_config(&ctx.runtime.config_store).await?;
        let (monitored_cols, excluded_tmdb_ids, movie_libs, root_folders_by_lib) = {
            let conn = ctx.runtime.db.read().conn();
            let cols = collections::Entity::find()
                .filter(collections::Column::Monitored.eq(true))
                .order_by_asc(collections::Column::Id)
                .all(conn)
                .await?;
            if cols.is_empty() {
                (cols, HashSet::new(), Vec::new(), HashMap::new())
            } else {
                let excluded: HashSet<i32> = import_exclusions::Entity::find()
                    .filter(import_exclusions::Column::MediaType.eq(MediaType::Movie.as_str()))
                    .all(conn)
                    .await?
                    .into_iter()
                    .filter_map(|e| e.tmdb_id)
                    .collect();
                let libs = libraries::Entity::find()
                    .filter(libraries::Column::MediaType.eq(MediaType::Movie.as_str()))
                    .order_by_desc(libraries::Column::IsDefault)
                    .order_by_asc(libraries::Column::Id)
                    .all(conn)
                    .await?;
                let rfs = root_folders::Entity::find()
                    .order_by_asc(root_folders::Column::Id)
                    .all(conn)
                    .await?;
                let mut rfs_by_lib: HashMap<i64, Vec<root_folders::Model>> = HashMap::new();
                for rf in rfs {
                    rfs_by_lib.entry(rf.library_id).or_default().push(rf);
                }
                (cols, excluded, libs, rfs_by_lib)
            }
        };

        let libs_by_id: HashMap<i64, &libraries::Model> =
            movie_libs.iter().map(|l| (l.id, l)).collect();
        let today = Utc::now().format("%Y-%m-%d").to_string();
        let ninety_days_out = (Utc::now() + chrono::Duration::days(90))
            .format("%Y-%m-%d")
            .to_string();
        let mut added_movies = 0usize;
        let mut searches_enqueued = 0usize;

        for col in monitored_cols {
            if ctx.cancel.is_cancelled() {
                anyhow::bail!("Collection sync cancelled");
            }
            let missing_parts = {
                let conn = ctx.runtime.db.read().conn();
                collection_parts::Entity::find()
                    .filter(collection_parts::Column::CollectionId.eq(col.id))
                    .filter(collection_parts::Column::MediaItemId.is_null())
                    .order_by_asc(collection_parts::Column::ReleaseDate)
                    .order_by_asc(collection_parts::Column::TmdbMovieId)
                    .all(conn)
                    .await?
            };
            if missing_parts.is_empty() {
                continue;
            }
            let min_avail = col
                .minimum_availability
                .parse::<MinimumAvailability>()
                .unwrap_or(MinimumAvailability::Released);

            for part in missing_parts {
                if ctx.cancel.is_cancelled() {
                    anyhow::bail!("Collection sync cancelled");
                }
                if part.tmdb_movie_id <= 0 || excluded_tmdb_ids.contains(&part.tmdb_movie_id) {
                    continue;
                }
                // Skip daily TMDB detail polls for far-future sequels when collection requires release.
                if min_avail != MinimumAvailability::Announced
                    && part
                        .release_date
                        .as_deref()
                        .map(str::trim)
                        .is_some_and(|d| d.len() >= 10 && &d[..10] > ninety_days_out.as_str())
                {
                    continue;
                }

                let details = match tokio::select! {
                    _ = ctx.cancel.cancelled() => anyhow::bail!("Collection sync cancelled"),
                    r = tmdb.movie_details(part.tmdb_movie_id) => r,
                } {
                    Ok(d) => d,
                    Err(err) => {
                        failed += 1;
                        tracing::warn!(
                            collection_id = col.id,
                            tmdb_movie_id = part.tmdb_movie_id,
                            error = %err,
                            "failed fetching TMDB movie details for monitored collection part"
                        );
                        continue;
                    }
                };

                if !movie_meets_minimum_availability(
                    min_avail,
                    &details.status,
                    details.in_cinemas_date.as_deref(),
                    details.digital_release_date.as_deref(),
                    details.physical_release_date.as_deref(),
                    &today,
                ) {
                    continue;
                }

                let mut ext_ids = vec![(
                    ExternalIdProvider::TmdbMovie,
                    details.tmdb_id.to_string(),
                )];
                if let Some(ref imdb) = details.imdb_id {
                    ext_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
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

                let item = match ctx
                    .runtime
                    .catalog
                    .upsert_movie(UpsertMovieInput {
                        title: details.title.clone(),
                        year: details.year,
                        overview: details.overview.clone(),
                        status: Some(details.status.clone()),
                        poster_url: details.poster_url.clone(),
                        backdrop_url: details.backdrop_url.clone(),
                        runtime_mins: details.runtime_mins,
                        content_rating: details.content_rating.clone(),
                        original_language: details.original_language.clone(),
                        collection_id: Some(CollectionId::new(col.id)),
                        in_cinemas_date: details.in_cinemas_date.clone(),
                        digital_release_date: details.digital_release_date.clone(),
                        physical_release_date: details.physical_release_date.clone(),
                        external_ids: ext_ids,
                        aliases,
                        genres: details.genres.clone(),
                        // Leave `synced_now = false` so metadata_refresh backfills full credits & ratings.
                        synced_now: false,
                    })
                    .await
                {
                    Ok(item) => item,
                    Err(err) => {
                        failed += 1;
                        tracing::warn!(
                            collection_id = col.id,
                            tmdb_movie_id = part.tmdb_movie_id,
                            error = %err,
                            "failed upserting movie from monitored collection"
                        );
                        continue;
                    }
                };

                let _ = ctx
                    .runtime
                    .catalog
                    .mark_movies_collection_checked(&[item.id])
                    .await;

                // Skip target creation if a version target already exists for this media item.
                let existing_targets = {
                    let conn = ctx.runtime.db.read().conn();
                    version_targets::Entity::find()
                        .filter(version_targets::Column::MediaItemId.eq(item.id.as_i64()))
                        .count(conn)
                        .await?
                };
                if existing_targets > 0 {
                    continue;
                }

                let routing_eval = if col.library_id.is_none() || col.root_folder_id.is_none() {
                    ctx.runtime
                        .routing
                        .evaluate_for_context(EvaluateRoutingInput {
                            stage: RoutingStage::Add,
                            media_type: MediaType::Movie,
                            media_item_id: Some(item.id),
                            tag_ids: Vec::new(),
                            genre_ids: item.genres.iter().map(|g| g.id).collect(),
                            quality_profile_id: col
                                .quality_profile_id
                                .map(QualityProfileId::new),
                            has_file: false,
                            file_resolution: None,
                            file_hdr_format: None,
                            content_rating: item.content_rating.clone(),
                            original_language: item.original_language.clone(),
                            edition: None,
                            proposed_folder_path: None,
                            proposed_label: None,
                            moving_target_id: None,
                        })
                        .await
                        .ok()
                } else {
                    None
                };

                let resolved_lib_id = col
                    .library_id
                    .map(LibraryId::new)
                    .or_else(|| {
                        routing_eval
                            .as_ref()
                            .and_then(|r| r.evaluation.target_library_id)
                    })
                    .or_else(|| movie_libs.first().map(|l| LibraryId::new(l.id)));

                let Some(lib_id) = resolved_lib_id else {
                    tracing::warn!(
                        collection_id = col.id,
                        "skipping monitored collection automation: no movie library available"
                    );
                    break;
                };

                let lib_rfs = root_folders_by_lib.get(&lib_id.as_i64());
                let rf_belongs = |rf_id: i64| {
                    lib_rfs.is_some_and(|list| list.iter().any(|rf| rf.id == rf_id))
                };
                let resolved_rf_id = col
                    .root_folder_id
                    .filter(|&rf_id| rf_belongs(rf_id))
                    .map(RootFolderId::new)
                    .or_else(|| {
                        routing_eval
                            .as_ref()
                            .and_then(|r| r.evaluation.target_root_folder_id)
                            .filter(|rf_id| rf_belongs(rf_id.as_i64()))
                    })
                    .or_else(|| {
                        lib_rfs
                            .and_then(|list| list.first())
                            .map(|rf| RootFolderId::new(rf.id))
                    });

                let Some(rf_id) = resolved_rf_id else {
                    tracing::warn!(
                        collection_id = col.id,
                        library_id = %lib_id,
                        "skipping monitored collection automation: no root folder for movie library"
                    );
                    break;
                };

                let resolved_profile_id = col
                    .quality_profile_id
                    .map(QualityProfileId::new)
                    .or_else(|| {
                        libs_by_id
                            .get(&lib_id.as_i64())
                            .and_then(|l| l.default_quality_profile_id)
                            .map(QualityProfileId::new)
                    });

                let rendered_folder = render_movie_folder(
                    &media_cfg,
                    &NamingContext {
                        title: item.title.clone(),
                        year: item.year,
                        tmdb_id: Some(details.tmdb_id),
                        imdb_id: details.imdb_id.clone(),
                        ..Default::default()
                    },
                );
                let folder_path = if rendered_folder.trim().is_empty() {
                    match item.year {
                        Some(y) => format!("{} ({y})", item.title),
                        None => item.title.clone(),
                    }
                } else {
                    rendered_folder
                };

                let label = routing_eval
                    .as_ref()
                    .and_then(|r| r.resolved_label.clone())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "Default".to_string());
                let (routing_mode, routed_by_rule_id) = if col.library_id.is_some() {
                    (RoutingMode::Pinned, None)
                } else {
                    (
                        RoutingMode::Auto,
                        routing_eval
                            .as_ref()
                            .and_then(|r| r.evaluation.matched_rule_id),
                    )
                };

                let created = match ctx
                    .runtime
                    .targets
                    .create_target_with_routing(
                        CreateVersionTargetInput {
                            media_item_id: item.id,
                            library_id: lib_id,
                            root_folder_id: rf_id,
                            label,
                            folder_path,
                            quality_profile_id: resolved_profile_id,
                            monitored: true,
                            monitor_preset: MonitorPreset::All,
                            monitor_new_items: marquee_domain::MonitorNewItems::All,
                            edition: None,
                            preferred_language: None,
                            minimum_availability: min_avail,
                            use_season_folders: false,
                            source_kind: SourceKind::Collection,
                            tag_ids: Vec::new(),
                            inherit_library_defaults: true,
                            inherit_library_default_tags: None,
                        },
                        routing_mode,
                        routed_by_rule_id,
                    )
                    .await
                {
                    Ok(t) => t,
                    Err(err) => {
                        failed += 1;
                        tracing::warn!(
                            collection_id = col.id,
                            media_item_id = %item.id,
                            error = %err,
                            "failed creating version target for monitored collection movie"
                        );
                        continue;
                    }
                };
                added_movies += 1;

                if col.search_on_add && !media_cfg.read_only_mode {
                    let target_id = created.summary.id;
                    if let Err(err) = ctx
                        .runtime
                        .jobs
                        .enqueue(EnqueueJobRequest {
                            kind: JOB_TARGET_SEARCH.to_string(),
                            queue_class: QueueClass::ExternalApi,
                            dedup_key: Some(target_search_dedup_key(target_id.as_i64())),
                            priority: 10,
                            payload: json!({ "version_target_id": target_id.as_i64() }),
                            max_attempts: 1,
                            created_by_user_id: None,
                        })
                        .await
                    {
                        tracing::warn!(
                            collection_id = col.id,
                            version_target_id = %target_id,
                            error = %err,
                            "failed enqueuing target_search for monitored collection movie"
                        );
                    } else {
                        searches_enqueued += 1;
                    }
                }
            }
        }

        let _ = ctx
            .report_progress(
                total,
                total,
                Some(format!(
                    "Collection sync finished ({synced} synced, {discovered} newly discovered, {added_movies} added, {failed} failed)"
                )),
            )
            .await;

        tracing::info!(
            discovered,
            synced,
            added_movies,
            searches_enqueued,
            failed,
            "completed collection sync"
        );
        Ok(Some(json!({
            "discovered": discovered,
            "synced": synced,
            "added_movies": added_movies,
            "searches_enqueued": searches_enqueued,
            "failed": failed,
            "message": format!("Synced {synced} collection(s) ({discovered} newly discovered, {added_movies} added)"),
        })))
    }
}
