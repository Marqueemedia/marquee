//! Admin quick-add orchestration (`AppRuntime::quick_add_media`).
//!
//! Owns atomic-intent coordination across `CatalogService`, `LibraryService`, `RoutingService`,
//! `TargetService`, and `JobEngine` for adding a title with routing-rule evaluation, library/root
//! folder fallback resolution, version target creation, and optional search job enqueueing.
//! Does *not* own HTTP auth/RBAC checks or audit logging (see `marquee-server/src/routes/media/catalog/request_media.rs`)
//! or user media requests (`crate::requests`).

use serde_json::json;

use marquee_domain::{
    EpisodeOrdering, ExternalIdProvider, JobId, LibraryId, MediaType, MinimumAvailability,
    MonitorNewItems, MonitorPreset, QualityProfileId, QueueClass, RootFolderId, RoutingMode,
    RoutingStage, SeriesType, SourceKind, TagId, UserId,
};

use crate::acquisition::JOB_TARGET_SEARCH;
use crate::catalog::{MediaItemDetail, UpsertMovieInput, UpsertSeriesInput};
use crate::error::CoreError;
use crate::jobs::{EnqueueJobRequest, target_search_dedup_key};
use crate::routing::EvaluateRoutingInput;
use crate::runtime::AppRuntime;
use crate::targets::{CreateVersionTargetInput, VersionTargetDetail};

/// Input payload for `AppRuntime::quick_add_media`.
#[derive(Debug, Clone)]
pub struct QuickAddMediaInput {
    pub media_type: MediaType,
    pub title: String,
    pub year: Option<i32>,
    pub tmdb_id: Option<i64>,
    pub tvdb_id: Option<i64>,
    pub imdb_id: Option<String>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub library_id: Option<LibraryId>,
    pub root_folder_id: Option<RootFolderId>,
    pub folder_path: Option<String>,
    pub label: Option<String>,
    pub quality_profile_id: Option<QualityProfileId>,
    pub monitored: bool,
    pub monitor_preset: Option<MonitorPreset>,
    pub monitor_new_items: Option<MonitorNewItems>,
    pub series_type: Option<SeriesType>,
    pub episode_ordering: Option<EpisodeOrdering>,
    pub minimum_availability: Option<MinimumAvailability>,
    pub use_season_folders: bool,
    pub tag_ids: Vec<TagId>,
    pub search_on_add: bool,
    pub created_by_user_id: Option<UserId>,
}

/// Outcome of `AppRuntime::quick_add_media`.
#[derive(Debug, Clone)]
pub struct QuickAddMediaResult {
    pub media_item: MediaItemDetail,
    pub target: VersionTargetDetail,
    pub library_id: LibraryId,
    pub search_job_id: Option<JobId>,
}

impl AppRuntime {
    /// Upserts a catalog movie/series, resolves its destination library and root folder
    /// (explicit -> routing rules -> default enabled library -> first matching library),
    /// creates its `version_target`, and optionally enqueues a `JOB_TARGET_SEARCH` job.
    pub async fn quick_add_media(
        &self,
        input: QuickAddMediaInput,
    ) -> Result<QuickAddMediaResult, CoreError> {
        let mut external_ids = Vec::new();
        if let Some(tid) = input.tmdb_id.filter(|&v| v > 0) {
            external_ids.push((ExternalIdProvider::tmdb_for(input.media_type), tid.to_string()));
        }
        if input.media_type != MediaType::Movie
            && let Some(tvdb) = input.tvdb_id.filter(|&v| v > 0)
        {
            external_ids.push((ExternalIdProvider::Tvdb, tvdb.to_string()));
        }
        if let Some(ref imdb) = input.imdb_id
            && !imdb.trim().is_empty()
        {
            external_ids.push((ExternalIdProvider::Imdb, imdb.trim().to_string()));
        }

        let mut media_item = match input.media_type {
            MediaType::Movie => {
                self.catalog
                    .upsert_movie(UpsertMovieInput {
                        title: input.title,
                        year: input.year,
                        overview: input.overview,
                        status: None,
                        poster_url: input.poster_url,
                        backdrop_url: input.backdrop_url,
                        runtime_mins: None,
                        content_rating: None,
                        original_language: None,
                        in_cinemas_date: None,
                        digital_release_date: None,
                        physical_release_date: None,
                        collection_id: None,
                        external_ids,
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
                        media_type: input.media_type,
                        title: input.title,
                        year: input.year,
                        overview: input.overview,
                        status: None,
                        poster_url: input.poster_url,
                        backdrop_url: input.backdrop_url,
                        runtime_mins: None,
                        content_rating: None,
                        original_language: None,
                        series_type: input.series_type.unwrap_or(
                            if input.media_type == MediaType::Anime {
                                SeriesType::Anime
                            } else {
                                SeriesType::Standard
                            },
                        ),
                        broadcast_type: None,
                        network_name: None,
                        episode_ordering: input.episode_ordering.unwrap_or(default_ordering),
                        tmdb_episode_group_id: None,
                        external_ids,
                        aliases: Vec::new(),
                        genres: Vec::new(),
                        synced_now: false,
                    })
                    .await?
            }
        };

        // Hydrate metadata before evaluating routing rules so metadata-conditioned rules
        // (original language, genres, certification) see the real title metadata on add.
        if media_item.last_metadata_sync_at.is_none()
            && media_item.external_ids.iter().any(|e| {
                matches!(
                    e.provider,
                    ExternalIdProvider::TmdbMovie
                        | ExternalIdProvider::TmdbTv
                        | ExternalIdProvider::Tvdb
                )
            })
        {
            match tokio::time::timeout(
                std::time::Duration::from_secs(10),
                self.catalog.refresh_media_metadata(
                    media_item.id,
                    Some(&self.quality),
                    &self.settings,
                ),
            )
            .await
            {
                Ok(Ok(refreshed)) => media_item = refreshed,
                Ok(Err(err)) => {
                    tracing::warn!(
                        media_item_id = %media_item.id,
                        error = %err,
                        "quick_add metadata refresh failed before routing evaluation; continuing"
                    );
                }
                Err(_) => {
                    tracing::warn!(
                        media_item_id = %media_item.id,
                        "quick_add metadata refresh timed out before routing evaluation; continuing"
                    );
                }
            }
        }

        // Resolve target library: explicit -> routing rules -> default enabled library for media_type -> first enabled/matching library.
        let libs = self.libraries.list().await?;
        let mut routed_root_folder_id = None;
        let mut routed_rule_default_label = None;
        let mut routed_library_label = None;
        let mut routed_by_rule_id = None;
        let chosen_lib_id = if let Some(explicit) = input.library_id {
            explicit
        } else {
            let routed_output = self
                .routing
                .evaluate_for_context(EvaluateRoutingInput {
                    stage: RoutingStage::Add,
                    media_type: input.media_type,
                    media_item_id: Some(media_item.id),
                    moving_target_id: None,
                    tag_ids: input.tag_ids.clone(),
                    genre_ids: media_item.genres.iter().map(|g| g.id).collect(),
                    quality_profile_id: input.quality_profile_id,
                    has_file: false,
                    file_resolution: None,
                    file_hdr_format: None,
                    content_rating: media_item.content_rating.clone(),
                    original_language: media_item.original_language.clone(),
                    edition: None,
                    proposed_folder_path: input.folder_path.clone(),
                    proposed_label: input.label.clone(),
                })
                .await
                .ok();
            let routed = if let Some(out) = routed_output
                && let Some(lib_id) = out.evaluation.target_library_id
            {
                routed_root_folder_id = out.evaluation.target_root_folder_id;
                routed_rule_default_label = out.evaluation.default_label;
                routed_library_label = out.resolved_label;
                routed_by_rule_id = out.evaluation.matched_rule_id;
                Some(lib_id)
            } else {
                None
            };
            routed
                .or_else(|| {
                    libs.iter()
                        .find(|l| l.media_type == input.media_type && l.enabled && l.is_default)
                        .map(|l| l.id)
                })
                .or_else(|| {
                    libs.iter()
                        .find(|l| l.media_type == input.media_type && l.enabled)
                        .map(|l| l.id)
                })
                .or_else(|| {
                    libs.iter()
                        .find(|l| l.media_type == input.media_type)
                        .map(|l| l.id)
                })
                .ok_or_else(|| {
                    CoreError::BadRequest(format!(
                        "No '{}' library is configured; create a library or pass library_id",
                        input.media_type.as_str()
                    ))
                })?
        };

        let lib = self.libraries.get(chosen_lib_id).await?;
        let root_folder_id = input
            .root_folder_id
            .or_else(|| {
                routed_root_folder_id
                    .filter(|rf_id| lib.root_folders.iter().any(|rf| rf.id == *rf_id))
            })
            .or_else(|| {
                lib.root_folders
                    .iter()
                    .find(|rf| rf.is_default)
                    .or_else(|| lib.root_folders.first())
                    .map(|rf| rf.id)
            })
            .ok_or_else(|| {
                CoreError::BadRequest(format!(
                    "Library '{}' has no root folders configured",
                    lib.name
                ))
            })?;

        let folder_path = input
            .folder_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                crate::targets::sanitize_default_folder_name(
                    &media_item.title,
                    media_item.year,
                    media_item.id.as_i64(),
                )
            });

        let effective_quality_profile_id = input.quality_profile_id.or_else(|| {
            let is_daily = input.series_type == Some(SeriesType::Daily)
                || media_item
                    .series_details
                    .as_ref()
                    .is_some_and(|sd| sd.series_type == SeriesType::Daily);
            if is_daily {
                lib.default_daily_quality_profile_id
                    .or(lib.default_quality_profile_id)
            } else {
                lib.default_quality_profile_id
            }
        });
        let explicit_label = input
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let profile_default_label = if explicit_label.is_none()
            && routed_rule_default_label.is_none()
            && let Some(pid) = effective_quality_profile_id
        {
            self.quality.default_label_for_profile(pid).await?
        } else {
            None
        };
        let label = explicit_label
            .or(routed_rule_default_label)
            .or(profile_default_label)
            .or(routed_library_label)
            .unwrap_or_else(|| "Default".to_string());

        let target = self
            .targets
            .create_target_with_routing(
                CreateVersionTargetInput {
                    media_item_id: media_item.id,
                    library_id: chosen_lib_id,
                    root_folder_id,
                    label,
                    folder_path,
                    quality_profile_id: effective_quality_profile_id,
                    monitored: input.monitored,
                    monitor_preset: input.monitor_preset.unwrap_or(lib.default_monitor_preset),
                    monitor_new_items: input.monitor_new_items.unwrap_or(MonitorNewItems::All),
                    edition: None,
                    preferred_language: None,
                    minimum_availability: input
                        .minimum_availability
                        .unwrap_or(lib.default_minimum_availability),
                    use_season_folders: input.use_season_folders,
                    source_kind: SourceKind::Manual,
                    tag_ids: input.tag_ids,
                    inherit_library_defaults: true,
                    inherit_library_default_tags: Some(true),
                },
                RoutingMode::Auto,
                routed_by_rule_id,
            )
            .await?;

        let mut search_job_id = None;
        if input.search_on_add && target.summary.monitored {
            let tid = target.summary.id;
            if let Ok(enqueued) = self
                .jobs
                .enqueue(EnqueueJobRequest {
                    kind: JOB_TARGET_SEARCH.to_string(),
                    queue_class: QueueClass::ExternalApi,
                    dedup_key: Some(target_search_dedup_key(tid.as_i64())),
                    priority: 10,
                    payload: json!({ "version_target_id": tid.as_i64() }),
                    max_attempts: 1,
                    created_by_user_id: input.created_by_user_id,
                })
                .await
            {
                search_job_id = Some(enqueued.job_id);
            }
        }

        Ok(QuickAddMediaResult {
            media_item,
            target,
            library_id: chosen_lib_id,
            search_job_id,
        })
    }
}
