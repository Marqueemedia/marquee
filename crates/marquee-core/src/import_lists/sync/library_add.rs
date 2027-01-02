//! `AddToLibrary` destination caching, catalog upsert, and target creation for import list syncs.
//!
//! Owns [`DestinationCache`], `add_item_to_library`, and `sanitize_folder_name`.
//! Does *not* own provider fetching (`sync::mod`) or `CreateRequest` dispatch (`sync::request_dispatch`).
//! Invariant: preloads enabled libraries, default root folders, and episode ordering once per sync
//! to avoid N+1 database queries inside the candidate loop.

use std::collections::HashMap;
use std::str::FromStr;

use marquee_db::entities::{libraries, root_folders};
use marquee_domain::{
    EpisodeOrdering, ExternalIdProvider, LibraryId, MediaType, MinimumAvailability, MonitorPreset,
    QualityProfileId, QueueClass, RootFolderId, RoutingStage, SeriesType, SourceKind,
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
use serde_json::json;

use crate::acquisition::JOB_TARGET_SEARCH;
use crate::catalog::{UpsertMovieInput, UpsertSeriesInput};
use crate::error::CoreError;
use crate::import_lists::ImportListService;
use crate::import_lists::resolve::ResolvedListItem;
use crate::import_lists::types::ImportListView;
use crate::jobs::{EnqueueJobRequest, target_search_dedup_key};
use crate::routing::EvaluateRoutingInput;
use crate::targets::CreateVersionTargetInput;

pub(super) struct DestinationCache {
    all_libs: Vec<libraries::Model>,
    by_id: HashMap<i64, libraries::Model>,
    default_root_by_lib: HashMap<i64, RootFolderId>,
    profile_default_labels: HashMap<i64, String>,
    default_episode_ordering: EpisodeOrdering,
}

impl DestinationCache {
    pub(super) async fn load(service: &ImportListService) -> Result<Self, CoreError> {
        let conn = service.db.read().conn();
        let all_libs = libraries::Entity::find()
            .filter(libraries::Column::Enabled.eq(true))
            .order_by_desc(libraries::Column::IsDefault)
            .order_by_asc(libraries::Column::Id)
            .all(conn)
            .await?;
        let by_id: HashMap<i64, libraries::Model> =
            all_libs.iter().cloned().map(|l| (l.id, l)).collect();

        let root_rows = root_folders::Entity::find()
            .order_by_desc(root_folders::Column::IsDefault)
            .order_by_asc(root_folders::Column::Id)
            .all(conn)
            .await?;
        let mut default_root_by_lib: HashMap<i64, RootFolderId> = HashMap::new();
        for rf in root_rows {
            default_root_by_lib
                .entry(rf.library_id)
                .or_insert_with(|| RootFolderId::new(rf.id));
        }

        let profile_default_labels = service.targets.quality.list_profile_default_labels().await?;
        let default_episode_ordering = service.settings.default_episode_ordering().await;

        Ok(Self {
            all_libs,
            by_id,
            default_root_by_lib,
            profile_default_labels,
            default_episode_ordering,
        })
    }
}

pub(super) fn sanitize_folder_name(title: &str, year: Option<i32>) -> String {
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

impl ImportListService {
    pub(super) async fn add_item_to_library(
        &self,
        list: &ImportListView,
        item: &ResolvedListItem,
        dest_cache: &DestinationCache,
    ) -> Result<(), CoreError> {
        let (library_id, root_folder_id, min_avail, use_season_folders, quality_profile_id, label) =
            self.resolve_destination(list, item, dest_cache).await?;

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
                        episode_ordering: dest_cache.default_episode_ordering,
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
                label,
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
                inherit_library_default_tags: None,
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
        list: &ImportListView,
        item: &ResolvedListItem,
        dest_cache: &DestinationCache,
    ) -> Result<
        (
            LibraryId,
            RootFolderId,
            MinimumAvailability,
            bool,
            Option<QualityProfileId>,
            String,
        ),
        CoreError,
    > {
        let mut routed_rule_label: Option<String> = None;
        let mut routed_fallback_label: Option<String> = None;
        let lib = if let Some(explicit_lib) = list.target_library_id {
            dest_cache
                .by_id
                .get(&explicit_lib.as_i64())
                .ok_or_else(|| {
                    CoreError::validation(
                        format!(
                            "Configured target library {} not found or disabled",
                            explicit_lib.as_i64()
                        ),
                        Some("target_library_id"),
                    )
                })?
        } else {
            let routed_out = self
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
                .ok();
            let routed = routed_out.and_then(|res| {
                let lid = res.evaluation.target_library_id?;
                let matched_lib = dest_cache.by_id.get(&lid.as_i64())?;
                routed_rule_label = res.evaluation.default_label;
                routed_fallback_label = res.resolved_label;
                Some(matched_lib)
            });

            match routed {
                Some(l) => l,
                None => dest_cache
                    .all_libs
                    .iter()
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
            *dest_cache.default_root_by_lib.get(&lib.id).ok_or_else(|| {
                CoreError::validation(
                    format!("Library '{}' has no root folder configured", lib.name),
                    Some("root_folder_id"),
                )
            })?
        };

        let min_avail = MinimumAvailability::from_str(&lib.default_minimum_availability)
            .unwrap_or(MinimumAvailability::Released);
        let quality_profile_id = list.quality_profile_id;
        let effective_profile_id = quality_profile_id
            .map(QualityProfileId::as_i64)
            .or(lib.default_quality_profile_id);
        let profile_default_label = effective_profile_id
            .and_then(|pid| dest_cache.profile_default_labels.get(&pid))
            .cloned();
        let label = routed_rule_label
            .or(profile_default_label)
            .or(routed_fallback_label)
            .unwrap_or_else(|| "Default".to_string());

        Ok((
            LibraryId::new(lib.id),
            root_folder_id,
            min_avail,
            lib.default_use_season_folders,
            quality_profile_id,
            label,
        ))
    }
}
