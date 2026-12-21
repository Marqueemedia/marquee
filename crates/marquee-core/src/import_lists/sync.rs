//! Import list sync engine: fetches remote provider lists, caches Discover snapshots,
//! and applies `AddToLibrary` or `CreateRequest` actions.
//!
//! Owns scheduled and on-demand list synchronization (`sync_due_lists`, `sync_list`).
//! Does *not* own import list CRUD (`import_lists::service`) or job registration (`import_lists::jobs`).
//! Invariants: all external HTTP calls occur outside DB write transactions; `CreateRequest`
//! hoists user/principal resolution once before the loop and refuses disabled or unpermitted users.

use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use chrono::{Duration, Utc};
use marquee_db::entities::{
    import_exclusions, import_list_items, import_lists, libraries, media_external_ids, media_items,
    root_folders,
};
use marquee_domain::{
    ExternalIdProvider, ImportListAction, ImportListId, ImportListMediaFilter,
    ImportListProviderType, LibraryId, MediaType, MinimumAvailability, MonitorPreset, QueueClass,
    RequestSource, RootFolderId, RoutingStage, SeriesType, SourceKind,
};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::{ExternalListItem, TraktApiError};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::ImportListService;
use super::types::ImportListSyncOutcome;
use crate::acquisition::JOB_TARGET_SEARCH;
use crate::catalog::{UpsertMovieInput, UpsertSeriesInput};
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::iam::IamService;
use crate::jobs::{EnqueueJobRequest, target_search_dedup_key};
use crate::requests::CreateRequestInput;
use crate::routing::EvaluateRoutingInput;
use crate::targets::CreateVersionTargetInput;

const MAX_EXTERNAL_ID_LOOKUPS_PER_SYNC: usize = 25;
const MAX_POSTER_ENRICHMENTS_PER_SYNC: usize = 25;

fn sanitize_folder_name(title: &str, year: Option<i32>) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let base = cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches('.')
        .trim()
        .to_string();
    let base = if base.is_empty() {
        "Imported Media".to_string()
    } else {
        base
    };
    match year {
        Some(y) if (1800..2200).contains(&y) => format!("{base} ({y})"),
        _ => base,
    }
}

fn matches_media_filter(filter: ImportListMediaFilter, mt: MediaType) -> bool {
    match filter {
        ImportListMediaFilter::All => true,
        ImportListMediaFilter::Movie => mt == MediaType::Movie,
        ImportListMediaFilter::Series => mt == MediaType::Series,
        ImportListMediaFilter::Anime => mt == MediaType::Anime,
    }
}

struct ResolvedListItem {
    rank: i32,
    media_type: MediaType,
    tmdb_id: i32,
    imdb_id: Option<String>,
    tvdb_id: Option<i32>,
    title: String,
    year: Option<i32>,
    poster_url: Option<String>,
    overview: Option<String>,
    vote_average: Option<f64>,
    score: Option<f64>,
}

impl ImportListService {
    pub async fn sync_due_lists(
        &self,
        cancel: CancellationToken,
    ) -> Result<Vec<ImportListSyncOutcome>, CoreError> {
        let lists = self.list().await?;
        let now = Utc::now();
        let mut outcomes = Vec::new();
        for list in lists {
            if cancel.is_cancelled() {
                break;
            }
            if !list.enabled {
                continue;
            }
            let due = match list.last_synced_at {
                None => true,
                Some(last) => {
                    now - last >= Duration::minutes(i64::from(list.sync_interval_minutes.max(60)))
                }
            };
            if !due {
                continue;
            }
            match self.sync_list(list.id, cancel.clone()).await {
                Ok(out) => outcomes.push(out),
                Err(err) => {
                    tracing::warn!(
                        import_list_id = list.id.as_i64(),
                        error = %redact_secrets_in_text(&err.to_string()),
                        "Scheduled import list sync failed"
                    );
                }
            }
        }
        Ok(outcomes)
    }

    pub async fn sync_list(
        &self,
        id: ImportListId,
        cancel: CancellationToken,
    ) -> Result<ImportListSyncOutcome, CoreError> {
        let list = self.get(id).await?;
        let mut outcome = ImportListSyncOutcome {
            import_list_id: id.as_i64(),
            ..Default::default()
        };

        let secret = self.resolve_list_secret(None, Some(id)).await?;
        let provider = match self
            .build_provider(
                list.provider,
                &list.config,
                secret.as_deref(),
                Some(id),
                None,
                false,
            )
            .await
        {
            Ok(p) => p,
            Err(e) => {
                let redacted = redact_secrets_in_text(&e.to_string());
                self.record_sync_status(id, "error", Some(redacted), 0)
                    .await;
                return Err(e);
            }
        };

        // 1. Fetch remote items outside any DB write transaction (with 1x OAuth refresh retry for Trakt).
        let raw_items: Vec<ExternalListItem> = match provider.fetch_items(500).await {
            Ok(items) => items,
            Err(e)
                if list.provider == ImportListProviderType::Trakt
                    && secret.is_some()
                    && e.downcast_ref::<TraktApiError>()
                        .is_some_and(TraktApiError::is_unauthorized) =>
            {
                // Re-read the stored secret in case proactive refresh rotated it prior to this 401.
                let latest_secret = self.resolve_list_secret(None, Some(id)).await?;
                let refreshed_provider = match self
                    .build_provider(
                        list.provider,
                        &list.config,
                        latest_secret.as_deref(),
                        Some(id),
                        None,
                        true,
                    )
                    .await
                {
                    Ok(p) => p,
                    Err(refresh_err) => {
                        let msg = redact_secrets_in_text(&refresh_err.to_string());
                        self.record_sync_status(id, "error", Some(msg), 0).await;
                        return Err(refresh_err);
                    }
                };
                match refreshed_provider.fetch_items(500).await {
                    Ok(items) => items,
                    Err(retry_err) => {
                        let msg = redact_secrets_in_text(&retry_err.to_string());
                        self.record_sync_status(id, "error", Some(msg.clone()), 0)
                            .await;
                        return Err(CoreError::External(msg));
                    }
                }
            }
            Err(e) => {
                let msg = redact_secrets_in_text(&e.to_string());
                self.record_sync_status(id, "error", Some(msg.clone()), 0)
                    .await;
                return Err(CoreError::External(msg));
            }
        };
        outcome.fetched = raw_items.len();

        // 2. Resolve TMDB IDs & missing poster URLs (local DB cache first, then bounded TMDB lookup).
        let fetched_tmdb_ids: Vec<i32> = raw_items
            .iter()
            .filter_map(|i| i.tmdb_id.filter(|&v| v > 0))
            .collect();
        let known_posters = self
            .load_known_posters_for_list(id, &fetched_tmdb_ids)
            .await?;
        let tmdb_client = self.settings.tmdb_client().await.ok();
        let mut external_lookups = 0usize;
        let mut poster_lookups = 0usize;
        let mut resolved: Vec<ResolvedListItem> = Vec::with_capacity(raw_items.len());
        let mut seen_keys: HashSet<(MediaType, i32)> = HashSet::new();

        for item in raw_items {
            if cancel.is_cancelled() {
                // Abort cleanly without wiping existing cached `import_list_items` with a prefix.
                return Ok(outcome);
            }
            let mut tmdb_id = item.tmdb_id.filter(|&v| v > 0);
            let mut poster_url = crate::sanitize_poster_url(item.poster_url.as_deref());
            if tmdb_id.is_none()
                && let Some(ref imdb) = item.imdb_id
                && external_lookups < MAX_EXTERNAL_ID_LOOKUPS_PER_SYNC
                && let Some(ref tmdb) = tmdb_client
            {
                external_lookups += 1;
                let found = match item.media_type {
                    MediaType::Movie => tmdb.find_movie_by_imdb_id(imdb).await.ok().flatten(),
                    MediaType::Series | MediaType::Anime => {
                        tmdb.find_tv_by_imdb_id(imdb).await.ok().flatten()
                    }
                };
                if let Some(first) = found {
                    tmdb_id = Some(first.tmdb_id);
                    if poster_url.is_none() {
                        poster_url = crate::sanitize_poster_url(first.poster_url.as_deref());
                    }
                }
            }
            let Some(tid) = tmdb_id else {
                continue;
            };
            if !seen_keys.insert((item.media_type, tid)) {
                continue;
            }
            if poster_url.is_none() {
                poster_url = known_posters.get(&(item.media_type, tid)).cloned();
            }
            if poster_url.is_none()
                && poster_lookups < MAX_POSTER_ENRICHMENTS_PER_SYNC
                && let Some(ref tmdb) = tmdb_client
            {
                poster_lookups += 1;
                let fetched = match item.media_type {
                    MediaType::Movie => tmdb
                        .movie_details(tid)
                        .await
                        .ok()
                        .and_then(|d| d.poster_url),
                    MediaType::Series | MediaType::Anime => tmdb
                        .tv_details(tid)
                        .await
                        .ok()
                        .and_then(|d| d.poster_url),
                };
                poster_url = crate::sanitize_poster_url(fetched.as_deref());
            }
            let vote_average = item.score.map(|s| (s / 10.0).clamp(0.0, 10.0));
            resolved.push(ResolvedListItem {
                rank: item.rank,
                media_type: item.media_type,
                tmdb_id: tid,
                imdb_id: item.imdb_id,
                tvdb_id: item.tvdb_id,
                title: item.title,
                year: item.year,
                poster_url,
                overview: item.overview,
                vote_average,
                score: item.score,
            });
        }

        // 3. Replace cached snapshot in `import_list_items` (powers ReadDb Discover shelves).
        let now = Utc::now().fixed_offset();
        let cached_count = resolved.len();
        let snapshot_rows: Vec<import_list_items::ActiveModel> = resolved
            .iter()
            .map(|item| import_list_items::ActiveModel {
                import_list_id: Set(id.as_i64()),
                rank: Set(item.rank),
                media_type: Set(item.media_type.as_str().to_string()),
                tmdb_id: Set(item.tmdb_id),
                imdb_id: Set(item.imdb_id.clone()),
                tvdb_id: Set(item.tvdb_id),
                title: Set(item.title.chars().take(500).collect()),
                year: Set(item.year),
                poster_url: Set(item.poster_url.clone()),
                overview: Set(item.overview.clone()),
                vote_average: Set(item.vote_average),
                synced_at: Set(now),
                ..Default::default()
            })
            .collect();

        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    import_list_items::Entity::delete_many()
                        .filter(import_list_items::Column::ImportListId.eq(id.as_i64()))
                        .exec(tx)
                        .await?;
                    if !snapshot_rows.is_empty() {
                        for chunk in snapshot_rows.chunks(100) {
                            import_list_items::Entity::insert_many(chunk.to_vec())
                                .exec(tx)
                                .await?;
                        }
                    }
                    Ok::<(), CoreError>(())
                })
            })
            .await?;
        outcome.cached_items = cached_count;

        // 4. If browse-only, we are done!
        if list.action == ImportListAction::BrowseOnly {
            self.record_sync_status(id, "ok", None, cached_count as i32)
                .await;
            self.events.publish(DomainEvent::ImportListSynced {
                import_list_id: id,
                item_count: cached_count as i32,
            });
            return Ok(outcome);
        }

        // 5. Load exclusions and existing catalog external IDs for fast deduplication.
        let (exclusions, existing_tmdb_keys) = {
            let conn = self.db.read().conn();
            let excl_rows = import_exclusions::Entity::find().all(conn).await?;
            let mut excl_set = HashSet::with_capacity(excl_rows.len());
            for e in excl_rows {
                if let Ok(mt) = MediaType::from_str(&e.media_type) {
                    excl_set.insert((mt, e.tmdb_id));
                }
            }
            let ext_rows = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.is_in(["tmdb_movie", "tmdb_tv"]))
                .all(conn)
                .await?;
            let mut existing = HashSet::with_capacity(ext_rows.len());
            for r in ext_rows {
                if let Ok(tid) = r.external_id.trim().parse::<i32>() {
                    if r.provider == "tmdb_movie" {
                        existing.insert((MediaType::Movie, tid));
                    } else {
                        existing.insert((MediaType::Series, tid));
                        existing.insert((MediaType::Anime, tid));
                    }
                }
            }
            (excl_set, existing)
        };

        // 6. For CreateRequest lists, resolve and validate the target requester ONCE before the loop
        //    so disabled or demoted users never generate requests (F-02).
        let request_principal = if list.action == ImportListAction::CreateRequest {
            let Some(uid) = list.request_user_id else {
                let msg = "Import list is missing request_user_id".to_string();
                outcome.errors += 1;
                self.record_sync_status(id, "error", Some(msg), cached_count as i32)
                    .await;
                self.events.publish(DomainEvent::ImportListSynced {
                    import_list_id: id,
                    item_count: cached_count as i32,
                });
                return Ok(outcome);
            };
            if list.quality_profile_id.is_none() {
                let msg = "Import list is missing quality_profile_id".to_string();
                outcome.errors += 1;
                self.record_sync_status(id, "error", Some(msg), cached_count as i32)
                    .await;
                self.events.publish(DomainEvent::ImportListSynced {
                    import_list_id: id,
                    item_count: cached_count as i32,
                });
                return Ok(outcome);
            }
            let conn = self.db.read().conn();
            let principal = match IamService::load_active_principal_conn(conn, uid).await? {
                Some(p) => p,
                None => {
                    let msg =
                        "Configured request_user_id user no longer exists or is disabled"
                            .to_string();
                    tracing::warn!(import_list_id = id.as_i64(), user_id = %uid, "{msg}");
                    outcome.errors += 1;
                    self.record_sync_status(id, "error", Some(msg), cached_count as i32)
                        .await;
                    self.events.publish(DomainEvent::ImportListSynced {
                        import_list_id: id,
                        item_count: cached_count as i32,
                    });
                    return Ok(outcome);
                }
            };
            if !principal.has_permission("requests.create")
                && !principal.has_permission("requests.manage")
            {
                let msg = "Configured request_user_id no longer holds 'requests.create' or 'requests.manage' permission"
                    .to_string();
                tracing::warn!(import_list_id = id.as_i64(), user_id = %uid, "{msg}");
                outcome.errors += 1;
                self.record_sync_status(id, "error", Some(msg), cached_count as i32)
                    .await;
                self.events.publish(DomainEvent::ImportListSynced {
                    import_list_id: id,
                    item_count: cached_count as i32,
                });
                return Ok(outcome);
            }
            Some(principal)
        } else {
            None
        };

        // 7. Process candidates up to `max_items_per_sync`.
        let mut additions_this_run = 0usize;
        let max_add = list.max_items_per_sync.clamp(1, 500) as usize;

        for item in &resolved {
            if cancel.is_cancelled() || additions_this_run >= max_add {
                break;
            }
            if !matches_media_filter(list.media_filter, item.media_type) {
                outcome.skipped_filtered += 1;
                continue;
            }
            if let Some(min_yr) = list.min_year
                && item.year.is_some_and(|y| y < min_yr)
            {
                outcome.skipped_filtered += 1;
                continue;
            }
            if let Some(min_rt) = list.min_rating
                && item.score.is_some_and(|s| s < min_rt)
            {
                outcome.skipped_filtered += 1;
                continue;
            }
            if exclusions.contains(&(item.media_type, item.tmdb_id)) {
                outcome.skipped_excluded += 1;
                continue;
            }
            if existing_tmdb_keys.contains(&(item.media_type, item.tmdb_id)) {
                outcome.skipped_existing += 1;
                continue;
            }

            match list.action {
                ImportListAction::BrowseOnly => {}
                ImportListAction::AddToLibrary => {
                    match self.add_item_to_library(&list, item).await {
                        Ok(()) => {
                            additions_this_run += 1;
                            outcome.added_to_library += 1;
                        }
                        Err(err) => {
                            tracing::warn!(
                                import_list_id = id.as_i64(),
                                tmdb_id = item.tmdb_id,
                                error = %err,
                                "Failed adding import list item to library"
                            );
                            outcome.errors += 1;
                        }
                    }
                }
                ImportListAction::CreateRequest => {
                    let Some(ref principal) = request_principal else {
                        outcome.errors += 1;
                        continue;
                    };
                    let Some(profile_id) = list.quality_profile_id else {
                        outcome.errors += 1;
                        continue;
                    };
                    let is_tv = matches!(item.media_type, MediaType::Series | MediaType::Anime);
                    let req_input = CreateRequestInput {
                        media_type: item.media_type,
                        tmdb_id: item.tmdb_id,
                        tvdb_id: item.tvdb_id,
                        imdb_id: item.imdb_id.clone(),
                        title: Some(item.title.clone()),
                        year: item.year,
                        poster_url: item.poster_url.clone(),
                        quality_profile_id: profile_id,
                        target_library_id: list.target_library_id,
                        seasons: Vec::new(),
                        all_seasons: is_tv,
                        monitor_future_seasons: is_tv,
                        note: Some(format!("Imported from list: {}", list.name)),
                        source: RequestSource::ImportList,
                    };
                    match self.requests.create_request(principal, req_input).await {
                        Ok(_) => {
                            additions_this_run += 1;
                            outcome.requests_created += 1;
                        }
                        Err(CoreError::Conflict(_)) => {
                            outcome.skipped_existing += 1;
                        }
                        Err(err) => {
                            tracing::warn!(
                                import_list_id = id.as_i64(),
                                tmdb_id = item.tmdb_id,
                                error = %err,
                                "Failed creating request from import list item"
                            );
                            outcome.errors += 1;
                        }
                    }
                }
            }
        }

        let status = if outcome.errors > 0 { "partial" } else { "ok" };
        let err_msg = (outcome.errors > 0)
            .then(|| format!("{} item(s) failed during sync", outcome.errors));
        self.record_sync_status(id, status, err_msg, cached_count as i32)
            .await;
        self.events.publish(DomainEvent::ImportListSynced {
            import_list_id: id,
            item_count: cached_count as i32,
        });
        Ok(outcome)
    }

    async fn add_item_to_library(
        &self,
        list: &super::types::ImportListView,
        item: &ResolvedListItem,
    ) -> Result<(), CoreError> {
        let (library_id, root_folder_id, min_avail, use_season_folders, quality_profile_id) =
            self.resolve_destination(list, item).await?;

        let mut ext_ids = vec![(
            ExternalIdProvider::tmdb_for(item.media_type),
            item.tmdb_id.to_string(),
        )];
        if let Some(ref imdb) = item.imdb_id {
            ext_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
        }
        if let Some(tvdb) = item.tvdb_id {
            ext_ids.push((ExternalIdProvider::Tvdb, tvdb.to_string()));
        }

        let media = match item.media_type {
            MediaType::Movie => {
                self.catalog
                    .upsert_movie(UpsertMovieInput {
                        title: item.title.clone(),
                        year: item.year,
                        overview: item.overview.clone(),
                        status: None,
                        poster_url: item.poster_url.clone(),
                        backdrop_url: None,
                        runtime_mins: None,
                        content_rating: None,
                        original_language: None,
                        collection_id: None,
                        in_cinemas_date: None,
                        digital_release_date: None,
                        physical_release_date: None,
                        external_ids: ext_ids,
                        aliases: Vec::new(),
                        genres: Vec::new(),
                        synced_now: false,
                    })
                    .await?
            }
            MediaType::Series | MediaType::Anime => {
                let default_ordering = self.settings.default_episode_ordering().await;
                self.catalog
                    .upsert_series(UpsertSeriesInput {
                        media_type: item.media_type,
                        title: item.title.clone(),
                        year: item.year,
                        overview: item.overview.clone(),
                        status: None,
                        poster_url: item.poster_url.clone(),
                        backdrop_url: None,
                        runtime_mins: None,
                        content_rating: None,
                        original_language: None,
                        series_type: if item.media_type == MediaType::Anime {
                            SeriesType::Anime
                        } else {
                            SeriesType::Standard
                        },
                        broadcast_type: None,
                        network_name: None,
                        episode_ordering: default_ordering,
                        tmdb_episode_group_id: None,
                        external_ids: ext_ids,
                        aliases: Vec::new(),
                        genres: Vec::new(),
                        synced_now: false,
                    })
                    .await?
            }
        };

        let folder_path = sanitize_folder_name(&item.title, item.year);
        let target = self
            .targets
            .create_target(CreateVersionTargetInput {
                media_item_id: media.id,
                library_id,
                root_folder_id,
                label: "Default".to_string(),
                folder_path,
                quality_profile_id,
                monitored: list.monitored,
                monitor_preset: MonitorPreset::All,
                edition: None,
                preferred_language: None,
                minimum_availability: min_avail,
                use_season_folders,
                source_kind: SourceKind::Manual,
                tag_ids: list.tag_ids.clone(),
                inherit_library_defaults: true,
            })
            .await?;

        if list.search_on_add && list.monitored {
            let _ = self
                .jobs
                .enqueue(EnqueueJobRequest {
                    kind: JOB_TARGET_SEARCH.to_string(),
                    queue_class: QueueClass::ExternalApi,
                    dedup_key: Some(target_search_dedup_key(target.summary.id.as_i64())),
                    priority: 5,
                    payload: json!({ "version_target_id": target.summary.id.as_i64() }),
                    max_attempts: 2,
                    created_by_user_id: None,
                })
                .await;
        }
        Ok(())
    }

    async fn resolve_destination(
        &self,
        list: &super::types::ImportListView,
        item: &ResolvedListItem,
    ) -> Result<
        (
            LibraryId,
            RootFolderId,
            MinimumAvailability,
            bool,
            Option<marquee_domain::QualityProfileId>,
        ),
        CoreError,
    > {
        let conn = self.db.read().conn();
        let all_libs = libraries::Entity::find()
            .filter(libraries::Column::Enabled.eq(true))
            .order_by_desc(libraries::Column::IsDefault)
            .order_by_asc(libraries::Column::Id)
            .all(conn)
            .await?;
        let by_id: HashMap<i64, libraries::Model> =
            all_libs.iter().cloned().map(|l| (l.id, l)).collect();

        let lib = if let Some(explicit_lib) = list.target_library_id {
            by_id.get(&explicit_lib.as_i64()).cloned().ok_or_else(|| {
                CoreError::validation(
                    format!("Configured target library {} not found or disabled", explicit_lib.as_i64()),
                    Some("target_library_id"),
                )
            })?
        } else {
            // Try Library Routing Rules first, then fall back to first enabled library of matching media_type.
            let routed = self
                .routing
                .evaluate_for_context(EvaluateRoutingInput {
                    stage: RoutingStage::Add,
                    media_type: item.media_type,
                    media_item_id: None,
                    moving_target_id: None,
                    tag_ids: list.tag_ids.clone(),
                    genre_ids: Vec::new(),
                    quality_profile_id: list.quality_profile_id,
                    has_file: false,
                    file_resolution: None,
                    file_hdr_format: None,
                    content_rating: None,
                    original_language: None,
                    edition: None,
                    proposed_folder_path: None,
                    proposed_label: None,
                })
                .await
                .ok()
                .and_then(|res| res.evaluation.target_library_id)
                .and_then(|lid| by_id.get(&lid.as_i64()).cloned());

            match routed {
                Some(l) => l,
                None => all_libs
                    .into_iter()
                    .find(|l| l.media_type == item.media_type.as_str())
                    .ok_or_else(|| {
                        CoreError::validation(
                            format!("No enabled library found for media type '{}'", item.media_type),
                            Some("target_library_id"),
                        )
                    })?,
            }
        };

        let root_folder_id = if let Some(rf) = list.root_folder_id {
            rf
        } else {
            let rf = root_folders::Entity::find()
                .filter(root_folders::Column::LibraryId.eq(lib.id))
                .order_by_desc(root_folders::Column::IsDefault)
                .order_by_asc(root_folders::Column::Id)
                .one(conn)
                .await?
                .ok_or_else(|| {
                    CoreError::validation(
                        format!("Library '{}' has no root folder configured", lib.name),
                        Some("root_folder_id"),
                    )
                })?;
            RootFolderId::new(rf.id)
        };

        let min_avail = MinimumAvailability::from_str(&lib.default_minimum_availability)
            .unwrap_or(MinimumAvailability::Released);
        let quality_profile_id = list
            .quality_profile_id
            .or_else(|| lib.default_quality_profile_id.map(marquee_domain::QualityProfileId::new));

        Ok((
            LibraryId::new(lib.id),
            root_folder_id,
            min_avail,
            lib.default_use_season_folders,
            quality_profile_id,
        ))
    }

    async fn load_known_posters_for_list(
        &self,
        list_id: ImportListId,
        tmdb_ids: &[i32],
    ) -> Result<HashMap<(MediaType, i32), String>, CoreError> {
        let conn = self.db.read().conn();
        let mut map = HashMap::new();

        // 1. Existing cached snapshot rows for this import list.
        let prev_rows = import_list_items::Entity::find()
            .filter(import_list_items::Column::ImportListId.eq(list_id.as_i64()))
            .filter(import_list_items::Column::PosterUrl.is_not_null())
            .all(conn)
            .await?;
        for row in prev_rows {
            if let (Ok(mt), Some(url)) = (MediaType::from_str(&row.media_type), row.poster_url)
                && let Some(clean) = crate::sanitize_poster_url(Some(&url))
            {
                map.insert((mt, row.tmdb_id), clean);
            }
        }

        // 2. Local catalog posters keyed strictly by the fetched TMDB IDs (chunked IN queries).
        let unique_ext_ids: Vec<String> = tmdb_ids
            .iter()
            .copied()
            .collect::<HashSet<i32>>()
            .into_iter()
            .map(|id| id.to_string())
            .collect();
        let mut ext_rows = Vec::new();
        for chunk in unique_ext_ids.chunks(500) {
            let rows = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.is_in(["tmdb_movie", "tmdb_tv"]))
                .filter(media_external_ids::Column::ExternalId.is_in(chunk.iter().cloned()))
                .all(conn)
                .await?;
            ext_rows.extend(rows);
        }
        if !ext_rows.is_empty() {
            let media_ids: Vec<i64> = ext_rows
                .iter()
                .map(|e| e.media_item_id)
                .collect::<HashSet<i64>>()
                .into_iter()
                .collect();
            let mut item_posters: HashMap<i64, String> = HashMap::new();
            for chunk in media_ids.chunks(500) {
                let rows: Vec<(i64, Option<String>)> = media_items::Entity::find()
                    .select_only()
                    .column(media_items::Column::Id)
                    .column(media_items::Column::PosterUrl)
                    .filter(media_items::Column::Id.is_in(chunk.iter().copied()))
                    .filter(media_items::Column::PosterUrl.is_not_null())
                    .into_tuple()
                    .all(conn)
                    .await?;
                for (id, poster_opt) in rows {
                    if let Some(clean) = crate::sanitize_poster_url(poster_opt.as_deref()) {
                        item_posters.insert(id, clean);
                    }
                }
            }
            for ext in ext_rows {
                if let (Ok(tid), Some(poster)) = (
                    ext.external_id.trim().parse::<i32>(),
                    item_posters.get(&ext.media_item_id),
                ) {
                    if ext.provider == "tmdb_movie" {
                        map.entry((MediaType::Movie, tid))
                            .or_insert_with(|| poster.clone());
                    } else {
                        map.entry((MediaType::Series, tid))
                            .or_insert_with(|| poster.clone());
                        map.entry((MediaType::Anime, tid))
                            .or_insert_with(|| poster.clone());
                    }
                }
            }
        }
        Ok(map)
    }

    async fn record_sync_status(
        &self,
        id: ImportListId,
        status: &str,
        error: Option<String>,
        item_count: i32,
    ) {
        let now = Utc::now().fixed_offset();
        let status_owned = status.to_string();
        let _ = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    if let Some(row) = import_lists::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    {
                        let mut am: import_lists::ActiveModel = row.into();
                        am.last_synced_at = Set(Some(now));
                        am.last_sync_status = Set(Some(status_owned));
                        am.last_sync_error = Set(error);
                        am.last_item_count = Set(item_count);
                        am.updated_at = Set(now);
                        am.update(tx).await?;
                    }
                    Ok::<(), CoreError>(())
                })
            })
            .await;
    }
}
