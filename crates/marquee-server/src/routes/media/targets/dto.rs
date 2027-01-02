//! OpenAPI (`utoipa::ToSchema`) DTOs for version target, monitoring, move, and file routes.
//!
//! Owns request/response payload structs, query parameters, and `From` conversions from
//! `marquee-core::targets` views. Does *not* contain HTTP handlers or validation side effects.
//! Invariants: all double-option (`Option<Option<T>>`) patch fields carry explicit
//! `#[schema(value_type = Option<T>)]` annotations so `openapi.json` stays accurate.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use marquee_core::{MediaFileView, TargetEpisodeView, VersionTargetDetail, VersionTargetSummary};
use marquee_domain::{
    EpisodeId, JobId, LibraryId, MediaFileId, MediaItemId, MinimumAvailability, MonitorPreset,
    QualityProfileId, RootFolderId, RoutingMode, RoutingRuleId, SourceKind, TagId,
    VersionTargetId,
};

use super::super::{default_true, deserialize_double_option};
use crate::routes::routing::{MoveCollisionActionBody, RoutingSuggestionResponse};

fn default_monitor_preset() -> MonitorPreset {
    MonitorPreset::All
}

fn default_min_avail() -> MinimumAvailability {
    MinimumAvailability::Released
}

fn default_source_kind() -> SourceKind {
    SourceKind::Manual
}

#[derive(Debug, Serialize, ToSchema)]
pub struct VersionTargetSummaryResponse {
    pub id: VersionTargetId,
    pub media_item_id: MediaItemId,
    pub library_id: LibraryId,
    pub root_folder_id: RootFolderId,
    pub label: String,
    pub folder_path: String,
    pub quality_profile_id: Option<QualityProfileId>,
    pub monitored: bool,
    pub monitor_preset: MonitorPreset,
    pub monitor_new_items: marquee_domain::MonitorNewItems,
    pub edition: Option<String>,
    pub preferred_language: Option<String>,
    pub minimum_availability: MinimumAvailability,
    pub use_season_folders: bool,
    pub source_kind: SourceKind,
    pub file_count: i32,
    pub total_size_bytes: i64,
    pub monitored_episode_count: i32,
    pub available_episode_count: i32,
    pub missing_monitored_count: i32,
    pub best_resolution: Option<String>,
    pub best_hdr: Option<String>,
    pub cutoff_met: bool,
    pub routing_mode: RoutingMode,
    pub routed_by_rule_id: Option<RoutingRuleId>,
    pub tag_ids: Vec<TagId>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<VersionTargetSummary> for VersionTargetSummaryResponse {
    fn from(v: VersionTargetSummary) -> Self {
        Self {
            id: v.id,
            media_item_id: v.media_item_id,
            library_id: v.library_id,
            root_folder_id: v.root_folder_id,
            label: v.label,
            folder_path: v.folder_path,
            quality_profile_id: v.quality_profile_id,
            monitored: v.monitored,
            monitor_preset: v.monitor_preset,
            monitor_new_items: v.monitor_new_items,
            edition: v.edition,
            preferred_language: v.preferred_language,
            minimum_availability: v.minimum_availability,
            use_season_folders: v.use_season_folders,
            source_kind: v.source_kind,
            file_count: v.file_count,
            total_size_bytes: v.total_size_bytes,
            monitored_episode_count: v.monitored_episode_count,
            available_episode_count: v.available_episode_count,
            missing_monitored_count: v.missing_monitored_count,
            best_resolution: v.best_resolution,
            best_hdr: v.best_hdr,
            cutoff_met: v.cutoff_met,
            routing_mode: v.routing_mode,
            routed_by_rule_id: v.routed_by_rule_id,
            tag_ids: v.tag_ids,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TargetEpisodeResponse {
    pub episode_id: EpisodeId,
    pub season_number: i32,
    pub episode_number: i32,
    pub monitored: bool,
    pub has_file: bool,
    pub cutoff_met: bool,
}

impl From<TargetEpisodeView> for TargetEpisodeResponse {
    fn from(v: TargetEpisodeView) -> Self {
        Self {
            episode_id: v.episode_id,
            season_number: v.season_number,
            episode_number: v.episode_number,
            monitored: v.monitored,
            has_file: v.has_file,
            cutoff_met: v.cutoff_met,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MediaFileResponse {
    pub id: MediaFileId,
    pub version_target_id: VersionTargetId,
    pub relative_path: String,
    pub size_bytes: i64,
    pub part_number: Option<i32>,
    pub resolution: Option<String>,
    pub video_codec: Option<String>,
    pub hdr_format: Option<String>,
    pub audio_codec: Option<String>,
    pub audio_channels: Option<String>,
    pub audio_languages: Option<String>,
    pub subtitle_languages: Option<String>,
    pub release_group: Option<String>,
    pub quality_source: Option<String>,
    pub quality_tier: Option<String>,
    pub custom_format_score: Option<i32>,
    pub edition: Option<String>,
    pub original_filename: Option<String>,
    pub indexer_flags: Vec<String>,
    pub revision: Option<String>,
    pub media_info_json: Option<String>,
    pub episode_ids: Vec<EpisodeId>,
    pub discovered_at: DateTime<Utc>,
}

impl From<MediaFileView> for MediaFileResponse {
    fn from(v: MediaFileView) -> Self {
        Self {
            id: v.id,
            version_target_id: v.version_target_id,
            relative_path: v.relative_path,
            size_bytes: v.size_bytes,
            part_number: v.part_number,
            resolution: v.resolution,
            video_codec: v.video_codec,
            hdr_format: v.hdr_format,
            audio_codec: v.audio_codec,
            audio_channels: v.audio_channels,
            audio_languages: v.audio_languages,
            subtitle_languages: v.subtitle_languages,
            release_group: v.release_group,
            quality_source: v.quality_source,
            quality_tier: v.quality_tier,
            custom_format_score: v.custom_format_score,
            edition: v.edition,
            original_filename: v.original_filename,
            indexer_flags: v.indexer_flags,
            revision: v.revision,
            media_info_json: v.media_info_json,
            episode_ids: v.episode_ids,
            discovered_at: v.discovered_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct VersionTargetDetailResponse {
    pub summary: VersionTargetSummaryResponse,
    pub files: Vec<MediaFileResponse>,
    pub episodes: Vec<TargetEpisodeResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub routing_suggestion: Option<RoutingSuggestionResponse>,
}

impl From<VersionTargetDetail> for VersionTargetDetailResponse {
    fn from(v: VersionTargetDetail) -> Self {
        Self {
            summary: v.summary.into(),
            files: v.files.into_iter().map(Into::into).collect(),
            episodes: v.episodes.into_iter().map(Into::into).collect(),
            routing_suggestion: v.routing_suggestion.map(Into::into),
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateTargetBody {
    pub library_id: LibraryId,
    pub root_folder_id: RootFolderId,
    #[serde(default)]
    pub label: Option<String>,
    pub folder_path: String,
    pub quality_profile_id: Option<QualityProfileId>,
    #[serde(default = "default_true")]
    pub monitored: bool,
    #[serde(default = "default_monitor_preset")]
    pub monitor_preset: MonitorPreset,
    #[serde(default)]
    pub monitor_new_items: marquee_domain::MonitorNewItems,
    pub edition: Option<String>,
    pub preferred_language: Option<String>,
    #[serde(default = "default_min_avail")]
    pub minimum_availability: MinimumAvailability,
    #[serde(default = "default_true")]
    pub use_season_folders: bool,
    #[serde(default = "default_source_kind")]
    pub source_kind: SourceKind,
    #[serde(default)]
    pub tag_ids: Vec<TagId>,
    #[serde(default)]
    pub inherit_library_defaults: bool,
    /// Optional override for inheriting library default tags independently from the quality profile.
    #[serde(default)]
    pub inherit_library_default_tags: Option<bool>,
    /// When true and the created target is monitored, enqueues a background `target_search` job.
    #[serde(default)]
    pub search_on_add: bool,
    #[serde(default)]
    pub routing_mode: Option<RoutingMode>,
    #[serde(default)]
    pub routed_by_rule_id: Option<RoutingRuleId>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateTargetBody {
    pub label: Option<String>,
    pub folder_path: Option<String>,
    pub root_folder_id: Option<RootFolderId>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<QualityProfileId>)]
    pub quality_profile_id: Option<Option<QualityProfileId>>,
    pub monitored: Option<bool>,
    pub monitor_preset: Option<MonitorPreset>,
    pub monitor_new_items: Option<marquee_domain::MonitorNewItems>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub edition: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub preferred_language: Option<Option<String>>,
    pub minimum_availability: Option<MinimumAvailability>,
    pub use_season_folders: Option<bool>,
    pub tag_ids: Option<Vec<TagId>>,
    pub routing_mode: Option<RoutingMode>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<RoutingRuleId>)]
    pub routed_by_rule_id: Option<Option<RoutingRuleId>>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct MoveTargetBody {
    pub dest_library_id: LibraryId,
    pub dest_root_folder_id: RootFolderId,
    pub dest_folder_path: Option<String>,
    pub new_label: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub new_edition: Option<Option<String>>,
    pub new_tag_ids: Option<Vec<TagId>>,
    #[serde(default = "default_true")]
    pub move_files: bool,
    #[serde(default)]
    pub collision_action: MoveCollisionActionBody,
    pub routing_mode: Option<RoutingMode>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<RoutingRuleId>)]
    pub routed_by_rule_id: Option<Option<RoutingRuleId>>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ApplyMonitorPresetBody {
    pub preset: MonitorPreset,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SetSeasonMonitoringBody {
    pub monitored: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SetEpisodesMonitoringBody {
    pub version_target_id: VersionTargetId,
    pub episode_ids: Vec<EpisodeId>,
    pub monitored: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct BulkEditTargetsBody {
    pub target_ids: Vec<VersionTargetId>,
    pub label: Option<String>,
    pub monitored: Option<bool>,
    pub monitor_preset: Option<MonitorPreset>,
    pub monitor_new_items: Option<marquee_domain::MonitorNewItems>,
    pub use_season_folders: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<QualityProfileId>)]
    pub quality_profile_id: Option<Option<QualityProfileId>>,
    pub root_folder_id: Option<RootFolderId>,
    pub minimum_availability: Option<MinimumAvailability>,
    #[serde(default)]
    pub add_tag_ids: Vec<TagId>,
    #[serde(default)]
    pub remove_tag_ids: Vec<TagId>,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct ListTargetsQuery {
    pub library_id: Option<i64>,
    pub media_item_id: Option<i64>,
    pub monitored: Option<bool>,
    #[serde(default)]
    pub wanted_missing: bool,
    #[serde(default)]
    pub wanted_cutoff: bool,
    pub tag_id: Option<i64>,
    pub quality_profile_id: Option<i64>,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct DeleteTargetQuery {
    #[serde(default)]
    pub delete_files: bool,
    #[serde(default)]
    pub add_import_exclusion: bool,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct ListFilesQuery {
    pub media_item_id: Option<i64>,
    pub version_target_id: Option<i64>,
    pub episode_id: Option<i64>,
    pub library_id: Option<i64>,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateMediaFileBody {
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub quality_tier: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub quality_source: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub resolution: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub edition: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub release_group: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub audio_languages: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub subtitle_languages: Option<Option<String>>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct RescanFilePathBody {
    pub path: String,
    #[serde(default = "default_true")]
    pub force_reprobe: bool,
    #[serde(default = "default_true")]
    pub prune_missing: bool,
    #[serde(default = "default_true")]
    pub refresh_media_servers: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RescanFilePathResponse {
    pub job_id: JobId,
    pub deduplicated: bool,
    pub version_target_id: VersionTargetId,
    pub media_item_id: MediaItemId,
    pub library_id: LibraryId,
    pub root_folder_id: RootFolderId,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_target_ids: Vec<VersionTargetId>,
}
