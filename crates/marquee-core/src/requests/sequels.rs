//! Missing-prequel discovery nudge and opt-in Watch-Completion sequel warm-up (`requests/`).
//!
//! Owns [`RequestService::find_missing_prequels`] (read-only TMDB Collection & AniList `PREQUEL`
//! enrichment for `get_request_options`) and `impl WatchCompletionHook for RequestService`
//! (opt-in `AutomationSettings::sequel_warmup_enabled` movie sequel & TV season `N+1` warm-up).
//! Does *not* import `retention/` or `media_watch_state` (receives post-commit
//! [`WatchCompletionEvent`]s exclusively via `hooks::WatchCompletionHook`).
//! Invariants: `find_missing_prequels` never fails `get_request_options` on upstream errors;
//! `on_watch_completions` enforces `sequel_warmup_enabled`, `import_exclusions`,
//! `max_auto_grabs_per_hour`, and a hard per-batch cap of 5 warm-ups.

use std::collections::{BTreeSet, HashSet};
use std::str::FromStr;

use async_trait::async_trait;
use chrono::{Duration, Utc};
use marquee_db::entities::{
    activity_history, anime_id_mappings, collection_parts, collections, episodes,
    import_exclusions, media_external_ids, media_items, media_requests, seasons,
    version_target_episodes, version_targets,
};
use marquee_db::rollups::{load_domain_quality_profile_in_tx, recompute_target_rollups};
use marquee_domain::{
    ExternalIdProvider, MediaItemId, MediaType, QualityProfileId, QueueClass, RequestSource,
    RequestStatus, VersionTargetId,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set};
use serde_json::json;

use super::RequestService;
use super::policy::resolve_principal_profile_grants_conn;
use super::types::{CreateRequestInput, MissingPrequelView};
use crate::error::CoreError;
use crate::hooks::{WatchCompletionEvent, WatchCompletionHook};
use crate::iam::IamService;
use crate::acquisition::JOB_TARGET_SEARCH;
use crate::jobs::{EnqueueJobRequest, target_search_dedup_key};

const MAX_PREQUELS_SHOWN: usize = 5;
const MAX_WARMUPS_PER_BATCH: usize = 5;

fn active_request_statuses() -> [&'static str; 5] {
    [
        RequestStatus::Pending.as_str(),
        RequestStatus::Approved.as_str(),
        RequestStatus::Processing.as_str(),
        RequestStatus::PartiallyAvailable.as_str(),
        RequestStatus::Available.as_str(),
    ]
}

fn release_sort_key(release_date: Option<&str>, year: Option<i32>) -> (String, i32) {
    if let Some(d) = release_date.map(str::trim).filter(|s| s.len() >= 4) {
        let yr = d[..4].parse::<i32>().ok().or(year).unwrap_or(9999);
        (d.to_string(), yr)
    } else if let Some(y) = year {
        (format!("{y:04}-12-31"), y)
    } else {
        ("9999-12-31".to_string(), 9999)
    }
}

fn is_released_on_or_before(
    release_date: Option<&str>,
    year: Option<i32>,
    today: &str,
    current_year: i32,
) -> bool {
    if let Some(d) = release_date.map(str::trim).filter(|s| s.len() >= 10) {
        return &d[..10] <= today;
    }
    if let Some(y) = year {
        return y <= current_year;
    }
    false
}

fn is_strictly_earlier(
    cand_date: Option<&str>,
    cand_year: Option<i32>,
    sel_date: Option<&str>,
    sel_year: Option<i32>,
) -> bool {
    match (
        cand_date.map(str::trim).filter(|s| s.len() >= 10),
        sel_date.map(str::trim).filter(|s| s.len() >= 10),
    ) {
        (Some(cd), Some(sd)) => cd[..10] < sd[..10],
        _ => match (cand_year, sel_year) {
            (Some(cy), Some(sy)) => cy < sy,
            _ => false,
        },
    }
}

#[derive(Clone)]
struct LocalCollectionPart {
    tmdb_id: i32,
    title: String,
    year: Option<i32>,
    release_date: Option<String>,
    poster_url: Option<String>,
}

impl RequestService {
    /// Returns up to 5 earlier released franchise installments (TMDB Movie Collections or
    /// AniList Anime `PREQUEL` relations) that are neither available locally nor actively
    /// requested. Reads from `ReadDb` with best-effort cached TMDB/AniList fallback.
    pub(super) async fn find_missing_prequels(
        &self,
        media_type: MediaType,
        tmdb_id: i32,
    ) -> Result<Vec<MissingPrequelView>, CoreError> {
        if tmdb_id <= 0 {
            return Ok(Vec::new());
        }
        match media_type {
            MediaType::Movie => self.find_missing_movie_prequels(tmdb_id).await,
            MediaType::Anime => self.find_missing_anime_prequels(tmdb_id).await,
            MediaType::Series => Ok(Vec::new()),
        }
    }

    async fn find_missing_movie_prequels(
        &self,
        tmdb_id: i32,
    ) -> Result<Vec<MissingPrequelView>, CoreError> {
        let conn = self.db.read().conn();
        let today = Utc::now().date_naive();
        let today_str = today.format("%Y-%m-%d").to_string();
        let current_year = chrono::Datelike::year(&today);

        // 1. Check local `collection_parts` first (zero external network calls).
        let mut collection_name: Option<String> = None;
        let mut parts: Vec<LocalCollectionPart> = Vec::new();
        if let Some(part_row) = collection_parts::Entity::find()
            .filter(collection_parts::Column::TmdbMovieId.eq(tmdb_id))
            .one(conn)
            .await?
        {
            collection_name = collections::Entity::find_by_id(part_row.collection_id)
                .one(conn)
                .await?
                .map(|c| c.title);
            parts = collection_parts::Entity::find()
                .filter(collection_parts::Column::CollectionId.eq(part_row.collection_id))
                .all(conn)
                .await?
                .into_iter()
                .map(|p| LocalCollectionPart {
                    tmdb_id: p.tmdb_movie_id,
                    title: p.title,
                    year: p.year,
                    release_date: p.release_date,
                    poster_url: p.poster_url,
                })
                .collect();
        }

        // 2. Best-effort fallback to TMDB movie -> collection details when unmapped locally.
        if parts.is_empty()
            && let Ok(client) = self.settings.tmdb_client().await
            && let Ok(movie) = client.movie_details(tmdb_id).await
            && let Some(col_tmdb_id) = movie.collection_tmdb_id
        {
            collection_name = movie.collection_name;
            if let Some(col_row) = collections::Entity::find()
                .filter(collections::Column::TmdbId.eq(col_tmdb_id))
                .one(conn)
                .await?
            {
                collection_name = Some(col_row.title);
                parts = collection_parts::Entity::find()
                    .filter(collection_parts::Column::CollectionId.eq(col_row.id))
                    .all(conn)
                    .await?
                    .into_iter()
                    .map(|p| LocalCollectionPart {
                        tmdb_id: p.tmdb_movie_id,
                        title: p.title,
                        year: p.year,
                        release_date: p.release_date,
                        poster_url: p.poster_url,
                    })
                    .collect();
            } else if let Ok(col) = client.collection_details(col_tmdb_id).await {
                collection_name = Some(col.title);
                parts = col
                    .parts
                    .into_iter()
                    .map(|p| LocalCollectionPart {
                        tmdb_id: p.tmdb_id,
                        title: p.title,
                        year: p.year,
                        release_date: p.release_date,
                        poster_url: p.poster_url,
                    })
                    .collect();
            }
        }

        let Some(selected) = parts.iter().find(|p| p.tmdb_id == tmdb_id) else {
            return Ok(Vec::new());
        };
        let sel_date = selected.release_date.as_deref();
        let sel_year = selected.year;

        let mut earlier: Vec<LocalCollectionPart> = parts
            .iter()
            .filter(|p| {
                p.tmdb_id != tmdb_id
                    && is_released_on_or_before(
                        p.release_date.as_deref(),
                        p.year,
                        &today_str,
                        current_year,
                    )
                    && is_strictly_earlier(
                        p.release_date.as_deref(),
                        p.year,
                        sel_date,
                        sel_year,
                    )
            })
            .cloned()
            .collect();
        if earlier.is_empty() {
            return Ok(Vec::new());
        }
        earlier.sort_by(|a, b| {
            release_sort_key(a.release_date.as_deref(), a.year)
                .cmp(&release_sort_key(b.release_date.as_deref(), b.year))
                .then_with(|| a.tmdb_id.cmp(&b.tmdb_id))
        });

        let candidate_ids: Vec<i32> = earlier.iter().map(|p| p.tmdb_id).collect();
        let unavailable = self
            .filter_missing_unrequested_tmdb_ids(MediaType::Movie, &candidate_ids)
            .await?;

        Ok(earlier
            .into_iter()
            .filter(|p| unavailable.contains(&p.tmdb_id))
            .take(MAX_PREQUELS_SHOWN)
            .map(|p| MissingPrequelView {
                media_type: MediaType::Movie,
                tmdb_id: p.tmdb_id,
                title: p.title,
                year: p.year,
                release_date: p.release_date,
                poster_url: p.poster_url,
                collection_name: collection_name.clone(),
            })
            .collect())
    }

    async fn find_missing_anime_prequels(
        &self,
        tmdb_id: i32,
    ) -> Result<Vec<MissingPrequelView>, CoreError> {
        let conn = self.db.read().conn();
        let Some(mapping) = anime_id_mappings::Entity::find()
            .filter(anime_id_mappings::Column::TmdbId.eq(tmdb_id))
            .one(conn)
            .await?
        else {
            return Ok(Vec::new());
        };
        let Some(anilist_id) = mapping.anilist_id else {
            return Ok(Vec::new());
        };
        let Ok(client) = self.settings.anime_client() else {
            return Ok(Vec::new());
        };
        let Ok(Some(info)) = client.fetch_anilist_by_id(anilist_id).await else {
            return Ok(Vec::new());
        };
        let prequel_al_ids: Vec<i32> = info
            .relations
            .iter()
            .filter(|r| r.relation_type.eq_ignore_ascii_case("PREQUEL") && r.anilist_id > 0)
            .map(|r| r.anilist_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if prequel_al_ids.is_empty() {
            return Ok(Vec::new());
        }

        let mapped = anime_id_mappings::Entity::find()
            .filter(anime_id_mappings::Column::AnilistId.is_in(prequel_al_ids))
            .all(conn)
            .await?;
        let mut tmdb_to_title: Vec<(i32, String)> = Vec::new();
        let mut seen = HashSet::new();
        for m in mapped {
            if let Some(tid) = m.tmdb_id
                && tid > 0
                && tid != tmdb_id
                && seen.insert(tid)
            {
                let title = info
                    .relations
                    .iter()
                    .find(|r| Some(r.anilist_id) == m.anilist_id)
                    .map(|r| r.title.clone())
                    .unwrap_or_else(|| format!("TMDB #{tid}"));
                tmdb_to_title.push((tid, title));
            }
        }
        if tmdb_to_title.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<i32> = tmdb_to_title.iter().map(|(tid, _)| *tid).collect();
        let unavailable = self
            .filter_missing_unrequested_tmdb_ids(MediaType::Anime, &ids)
            .await?;

        Ok(tmdb_to_title
            .into_iter()
            .filter(|(tid, _)| unavailable.contains(tid))
            .take(MAX_PREQUELS_SHOWN)
            .map(|(tid, title)| MissingPrequelView {
                media_type: MediaType::Anime,
                tmdb_id: tid,
                title,
                year: None,
                release_date: None,
                poster_url: None,
                collection_name: None,
            })
            .collect())
    }

    /// Returns the subset of `tmdb_ids` that are neither available on disk nor covered by an
    /// active `media_requests` row.
    async fn filter_missing_unrequested_tmdb_ids(
        &self,
        media_type: MediaType,
        tmdb_ids: &[i32],
    ) -> Result<HashSet<i32>, CoreError> {
        if tmdb_ids.is_empty() {
            return Ok(HashSet::new());
        }
        let conn = self.db.read().conn();
        let mut excluded: HashSet<i32> = HashSet::new();

        // Exclude any TMDB ID with an active request.
        let (_, scope_types) = super::service::request_target_media_scope(media_type);
        let active_reqs = media_requests::Entity::find()
            .filter(media_requests::Column::MediaType.is_in(scope_types.iter().copied()))
            .filter(media_requests::Column::TmdbId.is_in(tmdb_ids.to_vec()))
            .filter(media_requests::Column::Status.is_in(active_request_statuses()))
            .all(conn)
            .await?;
        for r in active_reqs {
            excluded.insert(r.tmdb_id);
        }

        // Exclude any TMDB ID already available on disk locally.
        let provider = ExternalIdProvider::tmdb_for(media_type);
        let id_strs: Vec<String> = tmdb_ids.iter().map(|i| i.to_string()).collect();
        let ext_rows = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
            .filter(media_external_ids::Column::ExternalId.is_in(id_strs))
            .all(conn)
            .await?;
        if !ext_rows.is_empty() {
            let item_ids: Vec<i64> = ext_rows.iter().map(|e| e.media_item_id).collect();
            let avail_items: HashSet<i64> = version_targets::Entity::find()
                .filter(version_targets::Column::MediaItemId.is_in(item_ids))
                .all(conn)
                .await?
                .into_iter()
                .filter(|vt| vt.file_count > 0 || vt.available_episode_count > 0)
                .map(|vt| vt.media_item_id)
                .collect();
            for e in ext_rows {
                if avail_items.contains(&e.media_item_id)
                    && let Ok(tid) = e.external_id.trim().parse::<i32>()
                {
                    excluded.insert(tid);
                }
            }
        }

        Ok(tmdb_ids
            .iter()
            .copied()
            .filter(|id| !excluded.contains(id))
            .collect())
    }

    async fn is_excluded_conn(
        &self,
        media_type: MediaType,
        tmdb_id: Option<i32>,
        tvdb_id: Option<i32>,
    ) -> Result<bool, CoreError> {
        let conn = self.db.read().conn();
        let scope = if media_type == MediaType::Movie {
            vec!["movie"]
        } else {
            vec!["series", "anime"]
        };
        let rows = import_exclusions::Entity::find()
            .filter(import_exclusions::Column::MediaType.is_in(scope))
            .all(conn)
            .await?;
        Ok(rows.iter().any(|r| {
            (tmdb_id.is_some() && r.tmdb_id == tmdb_id)
                || (tvdb_id.is_some() && r.tvdb_id == tvdb_id)
        }))
    }

    async fn warmup_movie_sequel(
        &self,
        event: &WatchCompletionEvent,
        auto_search: bool,
    ) -> Result<bool, CoreError> {
        let conn = self.db.read().conn();
        let Some(item) = media_items::Entity::find_by_id(event.media_item_id.as_i64())
            .one(conn)
            .await?
        else {
            return Ok(false);
        };
        if !item.media_type.eq_ignore_ascii_case("movie") {
            return Ok(false);
        }
        let Some(collection_id) = item.collection_id else {
            return Ok(false);
        };

        let today = Utc::now().date_naive();
        let today_str = today.format("%Y-%m-%d").to_string();
        let current_year = chrono::Datelike::year(&today);

        let mut parts = collection_parts::Entity::find()
            .filter(collection_parts::Column::CollectionId.eq(collection_id))
            .all(conn)
            .await?;
        parts.sort_by(|a, b| {
            release_sort_key(a.release_date.as_deref(), a.year)
                .cmp(&release_sort_key(b.release_date.as_deref(), b.year))
                .then_with(|| a.tmdb_movie_id.cmp(&b.tmdb_movie_id))
        });

        let cur_ext_tmdb = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::MediaItemId.eq(item.id))
            .filter(media_external_ids::Column::Provider.eq(ExternalIdProvider::TmdbMovie.as_str()))
            .one(conn)
            .await?
            .and_then(|e| e.external_id.trim().parse::<i32>().ok());
        let Some(cur_idx) = parts.iter().position(|p| {
            p.media_item_id == Some(item.id)
                || (cur_ext_tmdb.is_some() && Some(p.tmdb_movie_id) == cur_ext_tmdb)
        }) else {
            return Ok(false);
        };
        let Some(next) = parts.get(cur_idx + 1) else {
            return Ok(false);
        };
        if !is_released_on_or_before(
            next.release_date.as_deref(),
            next.year,
            &today_str,
            current_year,
        ) {
            return Ok(false);
        }

        if self
            .is_excluded_conn(MediaType::Movie, Some(next.tmdb_movie_id), None)
            .await?
        {
            return Ok(false);
        }

        let missing = self
            .filter_missing_unrequested_tmdb_ids(MediaType::Movie, &[next.tmdb_movie_id])
            .await?;
        if !missing.contains(&next.tmdb_movie_id) {
            return Ok(false);
        }

        // If the sequel already exists locally with an unmonitored target, monitor it directly.
        if let Some(ext) = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.eq(ExternalIdProvider::TmdbMovie.as_str()))
            .filter(media_external_ids::Column::ExternalId.eq(next.tmdb_movie_id.to_string()))
            .one(conn)
            .await?
            && let Some(vt) = version_targets::Entity::find()
                .filter(version_targets::Column::MediaItemId.eq(ext.media_item_id))
                .filter(version_targets::Column::FileCount.eq(0))
                .one(conn)
                .await?
        {
            if vt.monitored {
                return Ok(false);
            }
            let vt_id = vt.id;
            let mid = vt.media_item_id;
            let now = Utc::now().fixed_offset();
            self.db
                .write_tx_retry(|tx| {
                    Box::pin(async move {
                        let Some(row) = version_targets::Entity::find_by_id(vt_id).one(tx).await? else {
                            return Ok::<_, CoreError>(());
                        };
                        let mut am: version_targets::ActiveModel = row.into();
                        am.monitored = Set(true);
                        am.updated_at = Set(now);
                        am.update(tx).await?;
                        let _ = recompute_target_rollups(tx, VersionTargetId::new(vt_id), None, None).await?;
                        Ok(())
                    })
                })
                .await?;
            if auto_search {
                let _ = self
                    .jobs
                    .enqueue(EnqueueJobRequest {
                        kind: JOB_TARGET_SEARCH.to_string(),
                        queue_class: marquee_domain::QueueClass::ExternalApi,
                        dedup_key: Some(target_search_dedup_key(vt_id)),
                        priority: 4,
                        payload: json!({
                            "version_target_id": vt_id,
                            "media_item_id": mid,
                        }),
                        max_attempts: 1,
                        created_by_user_id: event.user_id,
                    })
                    .await;
            }
            return Ok(true);
        }

        // Otherwise queue a request on behalf of the watching user (if resolved and granted).
        let Some(uid) = event.user_id else {
            return Ok(false);
        };
        let Some(principal) = IamService::load_active_principal_conn(conn, uid).await? else {
            return Ok(false);
        };
        if !principal.has_permission("requests.create")
            && !principal.has_permission("requests.manage")
        {
            return Ok(false);
        }
        let (grants, _) =
            resolve_principal_profile_grants_conn(conn, &principal, MediaType::Movie).await?;
        let Some(first_grant) = grants.first() else {
            return Ok(false);
        };
        match self
            .create_request(
                &principal,
                CreateRequestInput {
                    media_type: MediaType::Movie,
                    tmdb_id: next.tmdb_movie_id,
                    tvdb_id: None,
                    imdb_id: None,
                    title: Some(next.title.clone()),
                    year: next.year,
                    poster_url: next.poster_url.clone(),
                    quality_profile_id: QualityProfileId::new(
                        first_grant.quality_profile_id.as_i64(),
                    ),
                    target_library_id: None,
                    seasons: Vec::new(),
                    all_seasons: false,
                    monitor_future_seasons: false,
                    note: Some("Auto-queued by Sequel Warm-Up".to_string()),
                    source: RequestSource::Manual,
                    also_request_prequel_tmdb_ids: Vec::new(),
                },
            )
            .await
        {
            Ok(_) => Ok(true),
            Err(
                CoreError::Conflict(_)
                | CoreError::TooManyRequests(_)
                | CoreError::Forbidden(_),
            ) => Ok(false),
            Err(err) => {
                tracing::debug!(
                    tmdb_id = next.tmdb_movie_id,
                    error = %err,
                    "Sequel Warm-Up movie request skipped"
                );
                Ok(false)
            }
        }
    }

    async fn warmup_next_season(
        &self,
        event: &WatchCompletionEvent,
        episode_id: i64,
        auto_search: bool,
    ) -> Result<bool, CoreError> {
        let conn = self.db.read().conn();
        let Some(ep) = episodes::Entity::find_by_id(episode_id).one(conn).await? else {
            return Ok(false);
        };
        if ep.season_number <= 0 {
            return Ok(false);
        }
        let today_str = Utc::now().date_naive().format("%Y-%m-%d").to_string();

        // Check that `ep` is the finale (highest aired episode_number) of its season.
        let season_eps = episodes::Entity::find()
            .filter(episodes::Column::MediaItemId.eq(ep.media_item_id))
            .filter(episodes::Column::SeasonNumber.eq(ep.season_number))
            .all(conn)
            .await?;
        let max_aired_ep = season_eps
            .iter()
            .filter(|e| {
                e.air_date
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|d| d.len() >= 10 && &d[..10] <= today_str.as_str())
            })
            .map(|e| e.episode_number)
            .max();
        if max_aired_ep != Some(ep.episode_number) {
            return Ok(false);
        }

        let Some(item) = media_items::Entity::find_by_id(ep.media_item_id)
            .one(conn)
            .await?
        else {
            return Ok(false);
        };
        let mt = MediaType::from_str(&item.media_type).unwrap_or(MediaType::Series);
        let ext_rows = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::MediaItemId.eq(item.id))
            .all(conn)
            .await?;
        let tmdb_id = ext_rows
            .iter()
            .find(|r| r.provider == ExternalIdProvider::TmdbTv.as_str())
            .and_then(|r| r.external_id.trim().parse::<i32>().ok());
        let tvdb_id = ext_rows
            .iter()
            .find(|r| r.provider == ExternalIdProvider::Tvdb.as_str())
            .and_then(|r| r.external_id.trim().parse::<i32>().ok());
        if self.is_excluded_conn(mt, tmdb_id, tvdb_id).await? {
            return Ok(false);
        }

        // Look for Season N+1 with at least one already-aired episode.
        let next_season_num = ep.season_number + 1;
        if seasons::Entity::find()
            .filter(seasons::Column::MediaItemId.eq(item.id))
            .filter(seasons::Column::SeasonNumber.eq(next_season_num))
            .one(conn)
            .await?
            .is_none()
        {
            return Ok(false);
        }
        let next_ep_ids: Vec<i64> = episodes::Entity::find()
            .filter(episodes::Column::MediaItemId.eq(item.id))
            .filter(episodes::Column::SeasonNumber.eq(next_season_num))
            .order_by_asc(episodes::Column::EpisodeNumber)
            .all(conn)
            .await?
            .into_iter()
            .filter(|e| {
                e.air_date
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|d| d.len() >= 10 && &d[..10] <= today_str.as_str())
            })
            .map(|e| e.id)
            .collect();
        if next_ep_ids.is_empty() {
            return Ok(false);
        }

        let targets = version_targets::Entity::find()
            .filter(version_targets::Column::MediaItemId.eq(item.id))
            .order_by_asc(version_targets::Column::Id)
            .all(conn)
            .await?;

        let mut warmed_target: Option<(i64, i64)> = None;
        for vt in targets {
            let vtes = version_target_episodes::Entity::find()
                .filter(version_target_episodes::Column::VersionTargetId.eq(vt.id))
                .filter(version_target_episodes::Column::EpisodeId.is_in(next_ep_ids.clone()))
                .all(conn)
                .await?;
            let unmonitored_missing: Vec<i64> = vtes
                .into_iter()
                .filter(|v| !v.monitored && !v.has_file)
                .map(|v| v.episode_id)
                .collect();
            if unmonitored_missing.is_empty() {
                continue;
            }
            let vt_id = vt.id;
            let qp_id = vt.quality_profile_id;
            self.db
                .write_tx_retry(|tx| {
                    let ep_ids = unmonitored_missing.clone();
                    Box::pin(async move {
                        for eid in ep_ids {
                            if let Some(row) =
                                version_target_episodes::Entity::find_by_id((vt_id, eid))
                                    .one(tx)
                                    .await?
                            {
                                let mut am: version_target_episodes::ActiveModel = row.into();
                                am.monitored = Set(true);
                                am.update(tx).await?;
                            }
                        }
                        let domain_prof = if let Some(pid) = qp_id {
                            load_domain_quality_profile_in_tx(tx, QualityProfileId::new(pid))
                                .await?
                        } else {
                            None
                        };
                        let _ = recompute_target_rollups(
                            tx,
                            VersionTargetId::new(vt_id),
                            domain_prof.as_ref(),
                            None,
                        )
                        .await?;
                        Ok::<_, CoreError>(())
                    })
                })
                .await?;
            warmed_target = Some((vt_id, vt.media_item_id));
            break;
        }

        if let Some((vt_id, mid)) = warmed_target {
            if auto_search {
                let _ = self
                    .jobs
                    .enqueue(EnqueueJobRequest {
                        kind: JOB_TARGET_SEARCH.to_string(),
                        queue_class: QueueClass::ExternalApi,
                        dedup_key: Some(target_search_dedup_key(vt_id)),
                        priority: 4,
                        payload: json!({
                            "version_target_id": vt_id,
                            "media_item_id": mid,
                            "season": next_season_num,
                        }),
                        max_attempts: 1,
                        created_by_user_id: event.user_id,
                    })
                    .await;
            }
            return Ok(true);
        }

        Ok(false)
    }
}

#[async_trait]
impl WatchCompletionHook for RequestService {
    async fn on_watch_completions(&self, events: &[WatchCompletionEvent]) {
        if events.is_empty() {
            return;
        }
        let Ok(auto_cfg) = self.settings.get_automation().await else {
            return;
        };
        if !auto_cfg.sequel_warmup_enabled {
            return;
        }

        let mut remaining_budget = MAX_WARMUPS_PER_BATCH;
        if auto_cfg.max_auto_grabs_per_hour > 0 {
            let cutoff = (Utc::now() - Duration::hours(1)).fixed_offset();
            let recent_grabs = activity_history::Entity::find()
                .filter(activity_history::Column::EventType.eq("grabbed"))
                .filter(activity_history::Column::CreatedAt.gte(cutoff))
                .count(self.db.read().conn())
                .await
                .unwrap_or(0);
            let hourly_left =
                (auto_cfg.max_auto_grabs_per_hour as u64).saturating_sub(recent_grabs);
            remaining_budget = remaining_budget.min(hourly_left as usize);
        }
        if remaining_budget == 0 {
            return;
        }

        let mut seen: HashSet<(MediaItemId, Option<i64>)> = HashSet::new();
        for ev in events {
            if remaining_budget == 0 {
                break;
            }
            if !seen.insert((ev.media_item_id, ev.episode_id)) {
                continue;
            }
            let warmed = match ev.episode_id {
                None => self
                    .warmup_movie_sequel(ev, auto_cfg.auto_search_on_add)
                    .await,
                Some(eid) => self
                    .warmup_next_season(ev, eid, auto_cfg.auto_search_on_add)
                    .await,
            };
            match warmed {
                Ok(true) => remaining_budget = remaining_budget.saturating_sub(1),
                Ok(false) => {}
                Err(err) => {
                    tracing::debug!(
                        media_item_id = ev.media_item_id.as_i64(),
                        episode_id = ?ev.episode_id,
                        error = %err,
                        "Sequel Warm-Up failed for watch completion"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "sequels_tests.rs"]
mod tests;
