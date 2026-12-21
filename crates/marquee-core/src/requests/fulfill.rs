//! Request fulfillment orchestration bridging approved requests to catalog targets and search jobs.
//!
//! Owns `fulfill_approved_request`: upserting catalog media items, evaluating routing rules,
//! creating/updating `version_targets`, and enqueueing `JOB_TARGET_SEARCH`. Does *not* own
//! request approval/policy checks (`requests::service`) or post-import status reconciliation
//! (`requests::reconcile`).
//! Invariant: external TMDB fetches happen outside DB write transactions; target locks guard mutations.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::str::FromStr;

use chrono::Utc;
use marquee_db::entities::{
    libraries, media_external_ids, media_request_seasons, media_requests, quality_profiles,
    root_folders, version_targets,
};
use marquee_domain::{
    EpisodeOrdering, ExternalIdProvider, LibraryId, MediaItemId, MediaRequestId, MediaType,
    MinimumAvailability, MonitorPreset, QualityProfileId, QueueClass, RequestStatus, RootFolderId,
    RoutingMode, RoutingRuleId, RoutingStage, SeriesType, SourceKind, UserId, VersionTargetId,
};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::metadata::{TmdbEpisodeSummary, TmdbMovieDetails, TmdbTvDetails};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set,
};
use serde_json::json;

use super::RequestService;
use super::reconcile::reconcile_requests_for_target_tx;
use super::service::update_request_seasons_status_tx;
use super::types::MediaRequestView;
use crate::acquisition::JOB_TARGET_SEARCH;
use crate::catalog::{
    UpsertAliasInput, UpsertEpisodeInput, UpsertMovieInput, UpsertSeasonInput, UpsertSeriesInput,
    detect_daily_series,
};
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::jobs::{EnqueueJobRequest, target_search_dedup_key};
use crate::routing::EvaluateRoutingInput;
use crate::targets::CreateVersionTargetInput;

fn sanitize_folder_segment(title: &str, year: Option<i32>) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let collapsed = cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches('.')
        .trim()
        .to_string();
    let base = if collapsed.is_empty() {
        "Requested Media".to_string()
    } else {
        collapsed
    };
    match year {
        Some(y) if y > 1800 && y < 2200 => format!("{base} ({y})"),
        _ => base,
    }
}

fn pick_non_colliding_label(preferred: &str, existing_labels: &BTreeSet<String>) -> String {
    let base = preferred.trim();
    let base = if base.is_empty() { "Default" } else { base };
    if !existing_labels.contains(base) {
        return base.to_string();
    }
    for idx in 2..=99 {
        let candidate = format!("{base} ({idx})");
        if !existing_labels.contains(&candidate) {
            return candidate;
        }
    }
    format!("{base}-{}", Utc::now().timestamp())
}

fn tmdb_aliases_to_inputs(
    title: &str,
    original_title: Option<&str>,
    original_language: Option<&str>,
    alternative_titles: Vec<String>,
) -> Vec<UpsertAliasInput> {
    let mut out = Vec::new();
    if let Some(orig) = original_title.map(str::trim).filter(|s| !s.is_empty())
        && !orig.eq_ignore_ascii_case(title.trim())
    {
        out.push(UpsertAliasInput {
            alias: orig.to_string(),
            language: original_language.map(str::to_string),
            source: "tmdb".to_string(),
        });
    }
    for alt in alternative_titles {
        let trimmed = alt.trim();
        if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case(title.trim()) {
            out.push(UpsertAliasInput {
                alias: trimmed.to_string(),
                language: None,
                source: "tmdb".to_string(),
            });
        }
    }
    out
}

struct DestinationResolution {
    library_id: LibraryId,
    library_name: String,
    root_folder_id: RootFolderId,
    default_minimum_availability: MinimumAvailability,
    default_use_season_folders: bool,
    resolved_label: Option<String>,
    routing_mode: RoutingMode,
    routed_by_rule_id: Option<RoutingRuleId>,
}

impl RequestService {
    /// Fulfills an approved (or retryable failed) request by upserting catalog metadata,
    /// routing/creating or reusing the matching `version_target`, enabling requested seasons,
    /// reconciling immediate availability, and enqueuing an automatic search when configured.
    ///
    /// External HTTP calls (TMDB) are strictly performed outside DB write transactions.
    /// Any fulfillment failure marks the request `status = 'failed'` with `failure_reason`
    /// so admins can inspect and retry it later.
    pub async fn fulfill_approved_request(
        &self,
        request_id: MediaRequestId,
    ) -> Result<MediaRequestView, CoreError> {
        let (req_row, season_rows) = {
            let conn = self.db.read().conn();
            let Some(req) = media_requests::Entity::find_by_id(request_id.as_i64())
                .one(conn)
                .await?
            else {
                return Err(CoreError::NotFound(format!(
                    "Request {} not found",
                    request_id.as_i64()
                )));
            };
            let seasons = media_request_seasons::Entity::find()
                .filter(media_request_seasons::Column::RequestId.eq(req.id))
                .order_by_asc(media_request_seasons::Column::SeasonNumber)
                .all(conn)
                .await?;
            (req, seasons)
        };

        let status = RequestStatus::from_str(&req_row.status)?;
        if !matches!(
            status,
            RequestStatus::Approved | RequestStatus::Processing | RequestStatus::Failed
        ) {
            return Err(CoreError::Conflict(format!(
                "Request {} is in status '{}' and cannot be fulfilled",
                request_id.as_i64(),
                status.as_str()
            )));
        }

        let media_type = MediaType::from_str(&req_row.media_type)?;
        let quality_profile_id = QualityProfileId::new(req_row.quality_profile_id);
        let requested_seasons: Vec<i32> = season_rows.iter().map(|s| s.season_number).collect();

        match self
            .run_fulfillment_pipeline(&req_row, media_type, quality_profile_id, &requested_seasons)
            .await
        {
            Ok((media_item_id, target_id, final_status)) => {
                let settings = self.get_settings().await?;
                if settings.auto_search_on_approve
                    && matches!(
                        final_status,
                        RequestStatus::Processing | RequestStatus::PartiallyAvailable
                    )
                {
                    let _ = self
                        .jobs
                        .enqueue(EnqueueJobRequest {
                            kind: JOB_TARGET_SEARCH.to_string(),
                            queue_class: QueueClass::ExternalApi,
                            dedup_key: Some(target_search_dedup_key(target_id.as_i64())),
                            priority: 5,
                            payload: json!({
                                "version_target_id": target_id.as_i64(),
                                "media_item_id": media_item_id.as_i64(),
                                "request_id": request_id.as_i64(),
                            }),
                            max_attempts: 1,
                            created_by_user_id: req_row.user_id.parse::<UserId>().ok(),
                        })
                        .await;
                }

                if let Ok(uid) = req_row.user_id.parse::<UserId>() {
                    self.events.publish(DomainEvent::RequestUpdated {
                        request_id,
                        user_id: uid,
                        status: final_status,
                    });
                }
                self.load_request_view_by_id(request_id).await
            }
            Err(err) => {
                let reason = redact_secrets_in_text(&err.to_string());
                let now = Utc::now().fixed_offset();
                let transitioned_to_failed = self
                    .db
                    .write_tx(|tx| {
                        let reason = reason.clone();
                        Box::pin(async move {
                            let lock_key = format!("marquee:req:id:{}", request_id.as_i64());
                            marquee_db::acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;
                            if let Some(row) =
                                media_requests::Entity::find_by_id(request_id.as_i64())
                                    .one(tx)
                                    .await?
                            {
                                let current = RequestStatus::from_str(&row.status)?;
                                if !matches!(
                                    current,
                                    RequestStatus::Approved
                                        | RequestStatus::Processing
                                        | RequestStatus::Failed
                                ) {
                                    return Ok::<_, CoreError>(false);
                                }
                                let mut active: media_requests::ActiveModel = row.into();
                                active.status = Set(RequestStatus::Failed.as_str().to_string());
                                active.failure_reason = Set(Some(reason));
                                active.updated_at = Set(now);
                                active.update(tx).await?;

                                update_request_seasons_status_tx(
                                    tx,
                                    request_id.as_i64(),
                                    RequestStatus::Failed,
                                    now,
                                )
                                .await?;
                                return Ok::<_, CoreError>(true);
                            }
                            Ok::<_, CoreError>(false)
                        })
                    })
                    .await?;
                if transitioned_to_failed
                    && let Ok(uid) = req_row.user_id.parse::<UserId>()
                {
                    self.events.publish(DomainEvent::RequestUpdated {
                        request_id,
                        user_id: uid,
                        status: RequestStatus::Failed,
                    });
                }
                self.load_request_view_by_id(request_id).await
            }
        }
    }

    async fn run_fulfillment_pipeline(
        &self,
        req: &media_requests::Model,
        media_type: MediaType,
        quality_profile_id: QualityProfileId,
        requested_seasons: &[i32],
    ) -> Result<(MediaItemId, VersionTargetId, RequestStatus), CoreError> {
        // 1. Resolve or create the catalog media item (TMDB fetches strictly outside write_tx).
        //    If the item already exists (e.g. an `anime` show requested via Discover/Plex as `series`),
        //    use the catalog row's actual `media_type` so routing matches the item's library type.
        let (media_item_id, effective_media_type) = self
            .ensure_catalog_item_for_request(req, media_type, requested_seasons)
            .await?;

        // 2. Look for an existing version target on this media item with the same quality profile
        //    (and matching target_library_id when explicitly pinned).
        let existing_target = {
            let conn = self.db.read().conn();
            let targets = version_targets::Entity::find()
                .filter(version_targets::Column::MediaItemId.eq(media_item_id.as_i64()))
                .filter(
                    version_targets::Column::QualityProfileId.eq(quality_profile_id.as_i64()),
                )
                .order_by_asc(version_targets::Column::Id)
                .all(conn)
                .await?;
            if let Some(pin_lib) = req.target_library_id {
                targets.into_iter().find(|t| t.library_id == pin_lib)
            } else {
                targets.into_iter().next()
            }
        };

        let target_id = if let Some(vt) = existing_target {
            let tid = VersionTargetId::new(vt.id);
            match effective_media_type {
                MediaType::Movie => {
                    if !vt.monitored && vt.file_count == 0 {
                        let _ = self
                            .targets
                            .update_target(
                                tid,
                                crate::targets::UpdateVersionTargetInput {
                                    monitored: Some(true),
                                    ..Default::default()
                                },
                            )
                            .await?;
                    }
                }
                MediaType::Series | MediaType::Anime => {
                    // Upgrade `none` -> `future` when the request asks to monitor future seasons,
                    // without downgrading broader presets such as `all` or `missing`.
                    if req.monitor_future_seasons
                        && vt.monitor_preset == MonitorPreset::None.as_str()
                    {
                        let _ = self
                            .targets
                            .update_target(
                                tid,
                                crate::targets::UpdateVersionTargetInput {
                                    monitor_preset: Some(MonitorPreset::Future),
                                    ..Default::default()
                                },
                            )
                            .await?;
                    }
                    // Additive season merge: enable monitoring on every newly requested season
                    // without disturbing any existing seasons' monitoring state.
                    for &sn in requested_seasons {
                        self.targets.set_season_monitoring(tid, sn, true).await?;
                    }
                }
            }
            tid
        } else {
            // 3. Resolve destination library + root folder via RoutingService or fallback.
            let dest = self
                .resolve_destination_for_request(
                    media_item_id,
                    effective_media_type,
                    quality_profile_id,
                    req.target_library_id.map(LibraryId::new),
                )
                .await?;

            // Compute non-colliding label & clean folder_path.
            let (profile_name, existing_labels) = {
                let conn = self.db.read().conn();
                let pname = quality_profiles::Entity::find_by_id(quality_profile_id.as_i64())
                    .one(conn)
                    .await?
                    .map(|p| p.name);
                let labels: BTreeSet<String> = version_targets::Entity::find()
                    .filter(version_targets::Column::MediaItemId.eq(media_item_id.as_i64()))
                    .filter(version_targets::Column::LibraryId.eq(dest.library_id.as_i64()))
                    .all(conn)
                    .await?
                    .into_iter()
                    .map(|t| t.label)
                    .collect();
                (pname, labels)
            };

            let preferred_label = dest
                .resolved_label
                .as_deref()
                .or(profile_name.as_deref())
                .unwrap_or(&dest.library_name);
            let label = pick_non_colliding_label(preferred_label, &existing_labels);
            let folder_path = sanitize_folder_segment(&req.title, req.year);

            // For TV/Anime with explicit season selection, start with `MonitorPreset::Future`
            // when `monitor_future_seasons` is enabled (so upcoming seasons auto-monitor on
            // metadata refresh) or `MonitorPreset::None` otherwise, then explicitly monitor the
            // requested seasons immediately.
            let monitor_preset = match effective_media_type {
                MediaType::Movie => MonitorPreset::All,
                MediaType::Series | MediaType::Anime => {
                    if requested_seasons.is_empty() {
                        MonitorPreset::All
                    } else if req.monitor_future_seasons {
                        MonitorPreset::Future
                    } else {
                        MonitorPreset::None
                    }
                }
            };

            let created = self
                .targets
                .create_target_with_routing(
                    CreateVersionTargetInput {
                        media_item_id,
                        library_id: dest.library_id,
                        root_folder_id: dest.root_folder_id,
                        label,
                        folder_path,
                        quality_profile_id: Some(quality_profile_id),
                        monitored: true,
                        monitor_preset,
                        edition: None,
                        preferred_language: None,
                        minimum_availability: dest.default_minimum_availability,
                        use_season_folders: dest.default_use_season_folders,
                        source_kind: SourceKind::Manual,
                        tag_ids: Vec::new(),
                        inherit_library_defaults: true,
                    },
                    dest.routing_mode,
                    dest.routed_by_rule_id,
                )
                .await?;

            let tid = created.summary.id;
            if matches!(effective_media_type, MediaType::Series | MediaType::Anime) {
                for &sn in requested_seasons {
                    self.targets.set_season_monitoring(tid, sn, true).await?;
                }
            }
            tid
        };

        // 4. Link request to media_item_id + version_target_id, transition to `processing`,
        //    and immediately reconcile in case files already satisfy the request.
        let req_id = req.id;
        let now = Utc::now().fixed_offset();
        let final_status = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let lock_key = format!("marquee:req:id:{req_id}");
                    marquee_db::acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;

                    let Some(row) = media_requests::Entity::find_by_id(req_id).one(tx).await?
                    else {
                        return Err(CoreError::NotFound(format!("Request {req_id} not found")));
                    };
                    let current = RequestStatus::from_str(&row.status)?;
                    if !matches!(
                        current,
                        RequestStatus::Approved | RequestStatus::Processing | RequestStatus::Failed
                    ) {
                        return Err(CoreError::Conflict(format!(
                            "Request {req_id} transitioned to '{}' during fulfillment",
                            current.as_str()
                        )));
                    }

                    let mut active: media_requests::ActiveModel = row.into();
                    active.media_item_id = Set(Some(media_item_id.as_i64()));
                    active.version_target_id = Set(Some(target_id.as_i64()));
                    active.status = Set(RequestStatus::Processing.as_str().to_string());
                    active.failure_reason = Set(None);
                    active.updated_at = Set(now);
                    active.update(tx).await?;

                    update_request_seasons_status_tx(tx, req_id, RequestStatus::Processing, now)
                        .await?;

                    let changed = reconcile_requests_for_target_tx(tx, target_id).await?;
                    let final_st = changed
                        .into_iter()
                        .find(|(id, _, _)| id.as_i64() == req_id)
                        .map(|(_, _, st)| st)
                        .unwrap_or(RequestStatus::Processing);
                    Ok::<_, CoreError>(final_st)
                })
            })
            .await?;

        Ok((media_item_id, target_id, final_status))
    }

    async fn ensure_catalog_item_for_request(
        &self,
        req: &media_requests::Model,
        media_type: MediaType,
        requested_seasons: &[i32],
    ) -> Result<(MediaItemId, MediaType), CoreError> {
        let provider = ExternalIdProvider::tmdb_for(media_type);
        let mut existing_id = if req.tmdb_id > 0 {
            media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
                .filter(media_external_ids::Column::ExternalId.eq(req.tmdb_id.to_string()))
                .one(self.db.read().conn())
                .await?
                .map(|row| MediaItemId::new(row.media_item_id))
        } else {
            None
        };
        if existing_id.is_none()
            && media_type != MediaType::Movie
            && let Some(tvdb_id) = req.tvdb_id.filter(|&v| v > 0)
        {
            existing_id = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.eq(ExternalIdProvider::Tvdb.as_str()))
                .filter(media_external_ids::Column::ExternalId.eq(tvdb_id.to_string()))
                .one(self.db.read().conn())
                .await?
                .map(|row| MediaItemId::new(row.media_item_id));
        }

        if let Some(mid) = existing_id {
            let actual_media_type =
                marquee_db::entities::media_items::Entity::find_by_id(mid.as_i64())
                    .one(self.db.read().conn())
                    .await?
                    .and_then(|m| MediaType::from_str(&m.media_type).ok())
                    .unwrap_or(media_type);
            return Ok((mid, actual_media_type));
        }

        // Best-effort TMDB fetch outside any DB transaction.
        match media_type {
            MediaType::Movie => {
                let tmdb_movie: Option<TmdbMovieDetails> =
                    if let Ok(client) = self.settings.tmdb_client().await {
                        client.movie_details(req.tmdb_id).await.ok()
                    } else {
                        None
                    };
                let input = if let Some(d) = tmdb_movie {
                    let mut ext_ids = vec![(ExternalIdProvider::TmdbMovie, d.tmdb_id.to_string())];
                    if let Some(ref imdb) = d.imdb_id {
                        ext_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
                    }
                    let aliases = tmdb_aliases_to_inputs(
                        &d.title,
                        d.original_title.as_deref(),
                        d.original_language.as_deref(),
                        d.alternative_titles,
                    );
                    UpsertMovieInput {
                        title: d.title,
                        year: d.year.or(req.year),
                        overview: d.overview,
                        status: Some(d.status),
                        poster_url: d.poster_url.or_else(|| req.poster_url.clone()),
                        backdrop_url: d.backdrop_url,
                        runtime_mins: d.runtime_mins,
                        content_rating: d.content_rating,
                        original_language: d.original_language,
                        collection_id: None,
                        in_cinemas_date: d.in_cinemas_date,
                        digital_release_date: d.digital_release_date,
                        physical_release_date: d.physical_release_date,
                        external_ids: ext_ids,
                        aliases,
                        genres: d.genres,
                        synced_now: true,
                    }
                } else {
                    let mut ext_ids = vec![(ExternalIdProvider::TmdbMovie, req.tmdb_id.to_string())];
                    if let Some(ref imdb) = req.imdb_id {
                        ext_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
                    }
                    UpsertMovieInput {
                        title: req.title.clone(),
                        year: req.year,
                        overview: None,
                        status: Some("released".to_string()),
                        poster_url: req.poster_url.clone(),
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
                    }
                };
                let detail = self.catalog.upsert_movie(input).await?;
                Ok((detail.id, MediaType::Movie))
            }
            MediaType::Series | MediaType::Anime => {
                let default_ordering = self.settings.default_episode_ordering().await;
                let tvdb_opt = self.settings.tvdb_client().await.ok();
                let tmdb_opt = self.settings.tmdb_client().await.ok();

                let series_type = if media_type == MediaType::Anime {
                    SeriesType::Anime
                } else {
                    SeriesType::Standard
                };

                // Prefer TVDB v4 when available and either default ordering is TVDB-backed or TMDB
                // is unconfigured, so TVDB-only installs and TVDB-default relay installs populate
                // matching episodes immediately on fulfillment.
                let prefer_tvdb = tvdb_opt.is_some()
                    && (matches!(
                        default_ordering,
                        EpisodeOrdering::TvdbAired | EpisodeOrdering::Absolute
                    ) || tmdb_opt.is_none());

                let mut tvdb_built: Option<(UpsertSeriesInput, Vec<UpsertSeasonInput>)> = None;
                if prefer_tvdb && let Some(ref tvdb_client) = tvdb_opt {
                    let mut target_tvdb = req.tvdb_id.filter(|&v| v > 0);
                    if target_tvdb.is_none()
                        && req.tmdb_id > 0
                        && let Some(ref tmdb_client) = tmdb_opt
                        && let Ok(details) = tmdb_client.tv_details(req.tmdb_id).await
                    {
                        target_tvdb = details.tvdb_id.filter(|&v| v > 0);
                    }
                    if target_tvdb.is_none()
                        && let Some(imdb) = req.imdb_id.as_deref().map(str::trim).filter(|s| !s.is_empty())
                        && let Ok(Some(hit)) = tvdb_client.find_series_by_remote_id(imdb).await
                    {
                        target_tvdb = Some(hit.tvdb_id);
                    }
                    if let Some(tid_tvdb) = target_tvdb
                        && let Ok(Some(ext)) = tvdb_client.series_extended(tid_tvdb).await
                    {
                        let tvdb_ordering = match default_ordering {
                            EpisodeOrdering::Absolute => EpisodeOrdering::Absolute,
                            _ => EpisodeOrdering::TvdbAired,
                        };
                        let season_type = if tvdb_ordering == EpisodeOrdering::Absolute {
                            "absolute"
                        } else {
                            "default"
                        };
                        let lang = tvdb_client.preferences().preferred_tvdb_episode_lang();
                        let mut eps = tvdb_client
                            .series_episodes_in_language(tid_tvdb, season_type, lang)
                            .await
                            .unwrap_or_default();
                        if eps.is_empty() && season_type == "absolute" {
                            eps = tvdb_client
                                .series_episodes_in_language(tid_tvdb, "default", lang)
                                .await
                                .unwrap_or_default();
                        }
                        let season_meta: HashMap<i32, &_> =
                            ext.seasons.iter().map(|s| (s.season_number, s)).collect();
                        let mut grouped: BTreeMap<i32, Vec<UpsertEpisodeInput>> = BTreeMap::new();
                        for ep in eps {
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
                        let seasons_in: Vec<UpsertSeasonInput> = grouped
                            .into_iter()
                            .map(|(snum, episodes)| {
                                let meta = season_meta.get(&snum);
                                let air_date = episodes.iter().find_map(|e| e.air_date.clone());
                                UpsertSeasonInput {
                                    season_number: snum,
                                    name: meta.and_then(|m| m.name.clone()),
                                    overview: None,
                                    poster_url: meta.and_then(|m| m.poster_url.clone()),
                                    air_date,
                                    episodes,
                                }
                            })
                            .collect();
                        let mut ext_ids =
                            vec![(ExternalIdProvider::Tvdb, ext.tvdb_id.to_string())];
                        if let Some(tid) = ext.tmdb_id.filter(|&v| v > 0).or((req.tmdb_id > 0).then_some(req.tmdb_id)) {
                            ext_ids.push((ExternalIdProvider::TmdbTv, tid.to_string()));
                        }
                        if let Some(imdb) = ext.imdb_id.as_ref().or(req.imdb_id.as_ref()) {
                            ext_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
                        }
                        let detected_series_type = if media_type == MediaType::Anime {
                            SeriesType::Anime
                        } else if detect_daily_series(None, &ext.genres, &seasons_in) {
                            SeriesType::Daily
                        } else {
                            SeriesType::Standard
                        };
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
                        let synced_now = !seasons_in.is_empty();
                        tvdb_built = Some((
                            UpsertSeriesInput {
                                media_type,
                                title: if ext.name.trim().is_empty() {
                                    req.title.clone()
                                } else {
                                    ext.name
                                },
                                year: ext.year.or(req.year),
                                overview: ext.overview,
                                status: ext.status,
                                poster_url: ext.poster_url.or_else(|| req.poster_url.clone()),
                                backdrop_url: ext.backdrop_url,
                                runtime_mins: ext.runtime_mins,
                                content_rating: ext.content_rating,
                                original_language: ext.original_language,
                                series_type: detected_series_type,
                                broadcast_type: None,
                                network_name: ext.network_name,
                                episode_ordering: tvdb_ordering,
                                tmdb_episode_group_id: None,
                                external_ids: ext_ids,
                                aliases,
                                genres: ext.genres,
                                synced_now,
                            },
                            seasons_in,
                        ));
                    }
                }

                let (input, seasons_in) = if let Some(built) = tvdb_built {
                    built
                } else {
                    let (tmdb_tv, season_eps): (
                        Option<TmdbTvDetails>,
                        Vec<(i32, Vec<TmdbEpisodeSummary>)>,
                    ) = if req.tmdb_id > 0
                        && let Some(ref client) = tmdb_opt
                    {
                        if let Ok(details) = client.tv_details(req.tmdb_id).await {
                            let seasons_to_fetch: BTreeSet<i32> = details
                                .seasons
                                .iter()
                                .map(|s| s.season_number)
                                .chain(requested_seasons.iter().copied())
                                .collect();
                            let mut fetched_eps = Vec::new();
                            for sn in seasons_to_fetch {
                                if let Ok(eps) = client.tv_season_episodes(req.tmdb_id, sn).await {
                                    fetched_eps.push((sn, eps));
                                }
                            }
                            (Some(details), fetched_eps)
                        } else {
                            (None, Vec::new())
                        }
                    } else {
                        (None, Vec::new())
                    };

                    if let Some(d) = tmdb_tv {
                        let mut ext_ids =
                            vec![(ExternalIdProvider::TmdbTv, d.tmdb_id.to_string())];
                        if let Some(tvdb) = d.tvdb_id.or(req.tvdb_id).filter(|&v| v > 0) {
                            ext_ids.push((ExternalIdProvider::Tvdb, tvdb.to_string()));
                        }
                        if let Some(imdb) = d.imdb_id.as_ref().or(req.imdb_id.as_ref()) {
                            ext_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
                        }
                        let mut eps_map: HashMap<i32, Vec<TmdbEpisodeSummary>> =
                            season_eps.into_iter().collect();
                        let seasons_in: Vec<UpsertSeasonInput> = d
                            .seasons
                            .into_iter()
                            .map(|s| {
                                let eps = eps_map
                                    .remove(&s.season_number)
                                    .unwrap_or_default()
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
                                    .collect();
                                UpsertSeasonInput {
                                    season_number: s.season_number,
                                    name: s.name,
                                    overview: s.overview,
                                    poster_url: s.poster_url,
                                    air_date: s.air_date,
                                    episodes: eps,
                                }
                            })
                            .collect();
                        let detected_series_type = if media_type == MediaType::Anime {
                            SeriesType::Anime
                        } else if detect_daily_series(
                            d.show_type.as_deref(),
                            &d.genres,
                            &seasons_in,
                        ) {
                            SeriesType::Daily
                        } else {
                            SeriesType::Standard
                        };
                        let aliases = tmdb_aliases_to_inputs(
                            &d.title,
                            d.original_name.as_deref(),
                            d.original_language.as_deref(),
                            d.alternative_titles,
                        );
                        (
                            UpsertSeriesInput {
                                media_type,
                                title: d.title,
                                year: d.year.or(req.year),
                                overview: d.overview,
                                status: Some(d.status),
                                poster_url: d.poster_url.or_else(|| req.poster_url.clone()),
                                backdrop_url: d.backdrop_url,
                                runtime_mins: d.runtime_mins,
                                content_rating: d.content_rating,
                                original_language: d.original_language,
                                series_type: detected_series_type,
                                broadcast_type: None,
                                network_name: d.network_name,
                                // Stamp TmdbAired because TMDB episodes were just populated.
                                episode_ordering: EpisodeOrdering::TmdbAired,
                                tmdb_episode_group_id: None,
                                external_ids: ext_ids,
                                aliases,
                                genres: d.genres,
                                synced_now: true,
                            },
                            seasons_in,
                        )
                    } else {
                        let mut ext_ids = Vec::new();
                        if req.tmdb_id > 0 {
                            ext_ids.push((ExternalIdProvider::TmdbTv, req.tmdb_id.to_string()));
                        }
                        if let Some(tvdb) = req.tvdb_id.filter(|&v| v > 0) {
                            ext_ids.push((ExternalIdProvider::Tvdb, tvdb.to_string()));
                        }
                        if let Some(ref imdb) = req.imdb_id {
                            ext_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
                        }
                        (
                            UpsertSeriesInput {
                                media_type,
                                title: req.title.clone(),
                                year: req.year,
                                overview: None,
                                status: Some("continuing".to_string()),
                                poster_url: req.poster_url.clone(),
                                backdrop_url: None,
                                runtime_mins: None,
                                content_rating: None,
                                original_language: None,
                                series_type,
                                broadcast_type: None,
                                network_name: None,
                                episode_ordering: default_ordering,
                                tmdb_episode_group_id: None,
                                external_ids: ext_ids,
                                aliases: Vec::new(),
                                genres: Vec::new(),
                                synced_now: false,
                            },
                            Vec::new(),
                        )
                    }
                };

                let detail = self.catalog.upsert_series(input).await?;
                if !seasons_in.is_empty() {
                    self.catalog
                        .sync_seasons_and_episodes(detail.id, seasons_in, None)
                        .await?;
                }
                Ok((detail.id, detail.media_type))
            }
        }
    }

    async fn resolve_destination_for_request(
        &self,
        media_item_id: MediaItemId,
        media_type: MediaType,
        quality_profile_id: QualityProfileId,
        explicit_library_id: Option<LibraryId>,
    ) -> Result<DestinationResolution, CoreError> {
        let conn = self.db.read().conn();

        if let Some(lib_id) = explicit_library_id {
            let Some(lib) = libraries::Entity::find_by_id(lib_id.as_i64())
                .one(conn)
                .await?
            else {
                return Err(CoreError::NotFound(format!(
                    "Target library {} not found",
                    lib_id.as_i64()
                )));
            };
            if lib.media_type != media_type.as_str() {
                return Err(CoreError::validation(
                    format!(
                        "Library '{}' is for '{}', cannot fulfill '{}' request",
                        lib.name,
                        lib.media_type,
                        media_type.as_str()
                    ),
                    Some("target_library_id"),
                ));
            }
            let rf = pick_default_root_folder(conn, lib.id).await?.ok_or_else(|| {
                CoreError::Conflict(format!(
                    "Library '{}' has no root folders configured",
                    lib.name
                ))
            })?;
            return Ok(DestinationResolution {
                library_id: LibraryId::new(lib.id),
                library_name: lib.name,
                root_folder_id: RootFolderId::new(rf.id),
                default_minimum_availability: MinimumAvailability::from_str(
                    &lib.default_minimum_availability,
                )
                .unwrap_or(MinimumAvailability::Released),
                default_use_season_folders: lib.default_use_season_folders,
                resolved_label: None,
                routing_mode: RoutingMode::Pinned,
                routed_by_rule_id: None,
            });
        }

        // Evaluate RoutingService first (`ReadDb`).
        let routing_out = self
            .routing
            .evaluate_for_context(EvaluateRoutingInput {
                stage: RoutingStage::Add,
                media_type,
                media_item_id: Some(media_item_id),
                moving_target_id: None,
                tag_ids: Vec::new(),
                genre_ids: Vec::new(),
                quality_profile_id: Some(quality_profile_id),
                has_file: false,
                file_resolution: None,
                file_hdr_format: None,
                content_rating: None,
                original_language: None,
                edition: None,
                proposed_folder_path: None,
                proposed_label: None,
            })
            .await?;

        if let (Some(lib_id), Some(rf_id)) = (
            routing_out.evaluation.target_library_id,
            routing_out.evaluation.target_root_folder_id,
        ) && let Some(lib) = libraries::Entity::find_by_id(lib_id.as_i64())
            .one(conn)
            .await?
        {
            return Ok(DestinationResolution {
                library_id: lib_id,
                library_name: lib.name,
                root_folder_id: rf_id,
                default_minimum_availability: MinimumAvailability::from_str(
                    &lib.default_minimum_availability,
                )
                .unwrap_or(MinimumAvailability::Released),
                default_use_season_folders: lib.default_use_season_folders,
                resolved_label: routing_out.resolved_label,
                routing_mode: RoutingMode::Auto,
                routed_by_rule_id: routing_out.evaluation.matched_rule_id,
            });
        }

        // Fallback: pick an enabled library matching `media_type` that has at least one root folder,
        // preferring a library whose default quality profile matches the requested profile.
        let matching_libs = libraries::Entity::find()
            .filter(libraries::Column::MediaType.eq(media_type.as_str()))
            .filter(libraries::Column::Enabled.eq(true))
            .order_by_desc(libraries::Column::IsDefault)
            .order_by_asc(libraries::Column::Id)
            .all(conn)
            .await?;

        let mut preferred_match = None;
        let mut first_valid = None;
        for lib in matching_libs {
            let Some(rf) = pick_default_root_folder(conn, lib.id).await? else {
                continue;
            };
            let res = DestinationResolution {
                library_id: LibraryId::new(lib.id),
                library_name: lib.name,
                root_folder_id: RootFolderId::new(rf.id),
                default_minimum_availability: MinimumAvailability::from_str(
                    &lib.default_minimum_availability,
                )
                .unwrap_or(MinimumAvailability::Released),
                default_use_season_folders: lib.default_use_season_folders,
                resolved_label: None,
                routing_mode: RoutingMode::Auto,
                routed_by_rule_id: None,
            };
            if lib.default_quality_profile_id == Some(quality_profile_id.as_i64()) {
                preferred_match = Some(res);
                break;
            }
            if first_valid.is_none() {
                first_valid = Some(res);
            }
        }

        preferred_match.or(first_valid).ok_or_else(|| {
            CoreError::Conflict(format!(
                "No enabled '{}' library with a root folder is configured to fulfill this request",
                media_type.as_str()
            ))
        })
    }
}

async fn pick_default_root_folder(
    conn: &sea_orm::DatabaseConnection,
    library_id: i64,
) -> Result<Option<root_folders::Model>, CoreError> {
    let folders = root_folders::Entity::find()
        .filter(root_folders::Column::LibraryId.eq(library_id))
        .order_by_asc(root_folders::Column::Id)
        .all(conn)
        .await?;
    Ok(folders
        .iter()
        .find(|f| f.is_default)
        .cloned()
        .or_else(|| folders.into_iter().next()))
}
