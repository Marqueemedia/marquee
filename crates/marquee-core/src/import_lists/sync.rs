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
    import_exclusions, import_list_items, import_lists, libraries,
    media_external_ids, root_folders,
};
use marquee_domain::{
    ExternalIdProvider, ImportListAction, ImportListId, ImportListMediaFilter,
    ImportListSyncLevel, LibraryId, MediaType, MinimumAvailability, MonitorPreset, QueueClass,
    RequestSource, RootFolderId, RoutingStage, SeriesType, SourceKind,
};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::lists::import_list_capabilities;
use marquee_integrations::ExternalListItem;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::ImportListService;
use super::oauth::is_oauth_unauthorized_error;
use super::resolve::{ResolvedListItem, load_local_resolution_cache, resolve_external_items};
use super::types::ImportListSyncOutcome;
use super::validation::scrub_secret_message;
use crate::acquisition::JOB_TARGET_SEARCH;
use crate::catalog::{UpsertMovieInput, UpsertSeriesInput};
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::iam::IamService;
use crate::jobs::{EnqueueJobRequest, target_search_dedup_key};
use crate::requests::CreateRequestInput;
use crate::routing::EvaluateRoutingInput;
use crate::targets::CreateVersionTargetInput;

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

impl ImportListService {
    pub async fn sync_due_lists(
        &self,
        cancel: CancellationToken,
    ) -> Result<Vec<ImportListSyncOutcome>, CoreError> {
        let lists = self.list_all_enabled().await?;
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
        let list = self.get_any(id).await?;
        let mut outcome = ImportListSyncOutcome {
            import_list_id: id.as_i64(),
            ..Default::default()
        };

        let secret = self
            .resolve_list_secret(None, Some(id), Some(list.provider))
            .await?;
        let is_personal = list.owner_user_id.is_some();
        let owner_user_id = list.owner_user_id;
        let provider = match self
            .build_provider(
                list.provider,
                &list.config,
                secret.as_deref().map(String::as_str),
                Some(id),
                None,
                false,
                !is_personal,
            )
            .await
        {
            Ok(p) => p,
            Err(e) => {
                let redacted =
                    scrub_secret_message(&e.to_string(), secret.as_deref().map(String::as_str));
                self.record_sync_status(id, "error", Some(redacted.clone()), 0)
                    .await;
                return Err(CoreError::External(redacted));
            }
        };

        // 1. Fetch remote items outside any DB write transaction (with 1x OAuth refresh retry
        // for Trakt, MyAnimeList, and OAuth-connected MDBList).
        let fetch_cap = import_list_capabilities(list.provider).max_items_per_sync as usize;
        let raw_items: Vec<ExternalListItem> = match provider.fetch_items(fetch_cap).await {
            Ok(items) => items,
            Err(e) if secret.is_some() && is_oauth_unauthorized_error(list.provider, &e) => {
                // Re-read the stored secret in case proactive refresh rotated it prior to this 401.
                let latest_secret = self
                    .resolve_list_secret(None, Some(id), Some(list.provider))
                    .await?;
                let refreshed_provider = match self
                    .build_provider(
                        list.provider,
                        &list.config,
                        latest_secret.as_deref().map(String::as_str),
                        Some(id),
                        None,
                        true,
                        !is_personal,
                    )
                    .await
                {
                    Ok(p) => p,
                    Err(refresh_err) => {
                        let msg = scrub_secret_message(
                            &refresh_err.to_string(),
                            latest_secret.as_deref().map(String::as_str),
                        );
                        self.record_sync_status(id, "error", Some(msg.clone()), 0)
                            .await;
                        return Err(CoreError::External(msg));
                    }
                };
                match refreshed_provider.fetch_items(fetch_cap).await {
                    Ok(items) => items,
                    Err(retry_err) => {
                        let msg = scrub_secret_message(
                            &retry_err.to_string(),
                            latest_secret.as_deref().map(String::as_str),
                        );
                        self.record_sync_status(id, "error", Some(msg.clone()), 0)
                            .await;
                        return Err(CoreError::External(msg));
                    }
                }
            }
            Err(e) => {
                let msg =
                    scrub_secret_message(&e.to_string(), secret.as_deref().map(String::as_str));
                self.record_sync_status(id, "error", Some(msg.clone()), 0)
                    .await;
                return Err(CoreError::External(msg));
            }
        };
        outcome.fetched = raw_items.len();

        // 2. Resolve TMDB IDs & missing poster URLs (local DB cache first, then bounded TMDB lookup).
        let local_cache =
            load_local_resolution_cache(self.db.read().conn(), id, &raw_items).await?;
        let tmdb_client = self.settings.tmdb_client().await.ok();
        let Some(resolved) =
            resolve_external_items(raw_items, &local_cache, tmdb_client.as_ref(), &cancel).await
        else {
            // Abort cleanly without wiping existing cached `import_list_items` with a prefix.
            return Ok(outcome);
        };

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
                owner_user_id,
                item_count: cached_count as i32,
            });
            return Ok(outcome);
        }

        // 5. Load exclusions and existing catalog external IDs for fast deduplication.
        let ((tmdb_exclusions, tvdb_exclusions), existing_tmdb_keys) = {
            let conn = self.db.read().conn();
            let excl_rows = import_exclusions::Entity::find().all(conn).await?;
            let mut tmdb_excl = HashSet::with_capacity(excl_rows.len());
            let mut tvdb_excl = HashSet::new();
            for e in excl_rows {
                if let Ok(mt) = MediaType::from_str(&e.media_type) {
                    if let Some(tid) = e.tmdb_id {
                        tmdb_excl.insert((mt, tid));
                    }
                    if let Some(tvdb) = e.tvdb_id {
                        tvdb_excl.insert((mt, tvdb));
                    }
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
            ((tmdb_excl, tvdb_excl), existing)
        };

        // 6. For CreateRequest lists, resolve and validate the target requester ONCE before the loop
        //    so disabled or demoted users never generate requests (F-02). For personal lists,
        //    missing `lists.personal` or `requests.create` gracefully degrades to BrowseOnly.
        let mut degraded_notice: Option<String> = None;
        let request_principal = if list.action == ImportListAction::CreateRequest {
            let Some(uid) = list.request_user_id.or(list.owner_user_id) else {
                let msg = "Import list is missing request_user_id".to_string();
                outcome.errors += 1;
                self.record_sync_status(id, "error", Some(msg), cached_count as i32)
                    .await;
                self.events.publish(DomainEvent::ImportListSynced {
                    import_list_id: id,
                    owner_user_id,
                    item_count: cached_count as i32,
                });
                return Ok(outcome);
            };
            if !is_personal && list.quality_profile_id.is_none() {
                let msg = "Import list is missing quality_profile_id".to_string();
                outcome.errors += 1;
                self.record_sync_status(id, "error", Some(msg), cached_count as i32)
                    .await;
                self.events.publish(DomainEvent::ImportListSynced {
                    import_list_id: id,
                    owner_user_id,
                    item_count: cached_count as i32,
                });
                return Ok(outcome);
            }
            let conn = self.db.read().conn();
            let principal = match IamService::load_active_principal_conn(conn, uid).await? {
                Some(p) => Some(p),
                None => {
                    if is_personal {
                        degraded_notice = Some(
                            "Auto-request skipped: owner account is disabled (synced browse-only)"
                                .to_string(),
                        );
                        None
                    } else {
                        let msg =
                            "Configured request_user_id user no longer exists or is disabled"
                                .to_string();
                        tracing::warn!(import_list_id = id.as_i64(), user_id = %uid, "{msg}");
                        outcome.errors += 1;
                        self.record_sync_status(id, "error", Some(msg), cached_count as i32)
                            .await;
                        self.events.publish(DomainEvent::ImportListSynced {
                            import_list_id: id,
                            owner_user_id,
                            item_count: cached_count as i32,
                        });
                        return Ok(outcome);
                    }
                }
            };
            match principal {
                Some(p)
                    if is_personal && !p.has_permission("lists.personal") =>
                {
                    degraded_notice = Some(
                        "Auto-request paused: 'lists.personal' permission was revoked (synced browse-only)"
                            .to_string(),
                    );
                    None
                }
                Some(p)
                    if !p.has_permission("requests.create")
                        && !p.has_permission("requests.manage") =>
                {
                    if is_personal {
                        degraded_notice = Some(
                            "Auto-request paused: 'requests.create' permission was revoked (synced browse-only)"
                                .to_string(),
                        );
                        None
                    } else {
                        let msg = "Configured request_user_id no longer holds 'requests.create' or 'requests.manage' permission"
                            .to_string();
                        tracing::warn!(import_list_id = id.as_i64(), user_id = %uid, "{msg}");
                        outcome.errors += 1;
                        self.record_sync_status(id, "error", Some(msg), cached_count as i32)
                            .await;
                        self.events.publish(DomainEvent::ImportListSynced {
                            import_list_id: id,
                            owner_user_id,
                            item_count: cached_count as i32,
                        });
                        return Ok(outcome);
                    }
                }
                other => other,
            }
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
            if tmdb_exclusions.contains(&(item.media_type, item.tmdb_id))
                || item
                    .tvdb_id
                    .is_some_and(|tvdb| tvdb_exclusions.contains(&(item.media_type, tvdb)))
            {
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
                    if is_personal {
                        outcome.skipped_filtered += 1;
                        continue;
                    }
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
                        if degraded_notice.is_none() {
                            outcome.errors += 1;
                        }
                        continue;
                    };
                    let profile_id = if let Some(pid) = list.quality_profile_id {
                        pid
                    } else {
                        let Ok((grants, _)) = crate::requests::resolve_principal_profile_grants_conn(
                            self.db.read().conn(),
                            principal,
                            item.media_type,
                        )
                        .await
                        else {
                            outcome.errors += 1;
                            continue;
                        };
                        let Some(first) = grants.first() else {
                            outcome.skipped_filtered += 1;
                            continue;
                        };
                        first.quality_profile_id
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

        // 8. Reconcile dropped items when `sync_level` is enabled on a global `AddToLibrary` list.
        // Guard against empty upstream fetches so transient provider hiccups never wipe a library.
        if list.action == ImportListAction::AddToLibrary
            && !is_personal
            && list.sync_level != ImportListSyncLevel::Disabled
            && !resolved.is_empty()
            && !cancel.is_cancelled()
        {
            self.reconcile_sync_level(&list, &resolved, &mut outcome)
                .await;
        }

        let status = if outcome.errors > 0 { "partial" } else { "ok" };
        let err_msg = if outcome.errors > 0 {
            Some(format!("{} item(s) failed during sync", outcome.errors))
        } else {
            degraded_notice
        };
        self.record_sync_status(id, status, err_msg, cached_count as i32)
            .await;
        self.events.publish(DomainEvent::ImportListSynced {
            import_list_id: id,
            owner_user_id,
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
                monitor_new_items: marquee_domain::MonitorNewItems::All,
                edition: None,
                preferred_language: None,
                minimum_availability: min_avail,
                use_season_folders,
                source_kind: SourceKind::Manual,
                tag_ids: list.tag_ids.clone(),
                inherit_library_defaults: true,
            })
            .await?;

        self.record_managed_target_provenance(
            list.id.as_i64(),
            target.summary.id.as_i64(),
            item.media_type.as_str().to_string(),
            item.tmdb_id,
        )
        .await;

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
