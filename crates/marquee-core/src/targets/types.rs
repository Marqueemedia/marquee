//! DTOs, filters, and mutation inputs for version targets, media files, moves, and exclusions.
//!
//! Owns `VersionTargetSummary`, `VersionTargetDetail`, `MediaFileView`, `TargetEpisodeView`,
//! `CreateVersionTargetInput`, `UpdateVersionTargetInput`, `MoveTargetRequest`/`MoveTargetResult`,
//! `MoveCollisionAction`, and `ImportExclusionView`. Does *not* own persistence (`targets::*`).
//! Invariants: double-option fields distinguish omitted updates from explicit `null` clears.

use chrono::{DateTime, Utc};
use marquee_domain::{
    EpisodeId, ImportExclusionId, LibraryId, MediaFileId, MediaItemId, MediaType,
    MinimumAvailability, MonitorNewItems, MonitorPreset, QualityProfileId, RootFolderId,
    RoutingMode, RoutingRuleId, SourceKind, TagId, VersionTargetId,
};
use serde::{Deserialize, Serialize};

use crate::routing::RoutingSuggestion;

#[derive(Debug, Clone, Serialize)]
pub struct VersionTargetSummary {
    pub id: VersionTargetId,
    pub media_item_id: MediaItemId,
    pub library_id: LibraryId,
    pub root_folder_id: RootFolderId,
    pub label: String,
    pub folder_path: String,
    pub quality_profile_id: Option<QualityProfileId>,
    pub monitored: bool,
    pub monitor_preset: MonitorPreset,
    pub monitor_new_items: MonitorNewItems,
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

#[derive(Debug, Clone, Serialize)]
pub struct TargetEpisodeView {
    pub episode_id: EpisodeId,
    pub season_number: i32,
    pub episode_number: i32,
    pub monitored: bool,
    pub has_file: bool,
    pub cutoff_met: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct MediaFileView {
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

#[derive(Debug, Clone, Serialize)]
pub struct VersionTargetDetail {
    pub summary: VersionTargetSummary,
    pub files: Vec<MediaFileView>,
    pub episodes: Vec<TargetEpisodeView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing_suggestion: Option<RoutingSuggestion>,
}

#[derive(Debug, Clone)]
pub struct CreateVersionTargetInput {
    pub media_item_id: MediaItemId,
    pub library_id: LibraryId,
    pub root_folder_id: RootFolderId,
    pub label: String,
    pub folder_path: String,
    pub quality_profile_id: Option<QualityProfileId>,
    pub monitored: bool,
    pub monitor_preset: MonitorPreset,
    pub monitor_new_items: MonitorNewItems,
    pub edition: Option<String>,
    pub preferred_language: Option<String>,
    pub minimum_availability: MinimumAvailability,
    pub use_season_folders: bool,
    pub source_kind: SourceKind,
    pub tag_ids: Vec<TagId>,
    pub inherit_library_defaults: bool,
    /// When `Some(true)`/`Some(false)`, overrides `inherit_library_defaults` specifically for
    /// library default tags (so passing an explicit `quality_profile_id` doesn't suppress tags).
    pub inherit_library_default_tags: Option<bool>,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateVersionTargetInput {
    pub label: Option<String>,
    pub folder_path: Option<String>,
    pub root_folder_id: Option<RootFolderId>,
    pub quality_profile_id: Option<Option<QualityProfileId>>,
    pub monitored: Option<bool>,
    pub monitor_preset: Option<MonitorPreset>,
    pub monitor_new_items: Option<MonitorNewItems>,
    pub edition: Option<Option<String>>,
    pub preferred_language: Option<Option<String>>,
    pub minimum_availability: Option<MinimumAvailability>,
    pub use_season_folders: Option<bool>,
    pub tag_ids: Option<Vec<TagId>>,
    pub routing_mode: Option<RoutingMode>,
    pub routed_by_rule_id: Option<Option<RoutingRuleId>>,
    /// Suppress enqueueing `JOB_TARGET_MOVE` for `auto_move_on_retag` rules (used by scanners,
    /// request fulfillment, and library-scoped Arr v3 callers).
    pub suppress_auto_move: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum MoveCollisionAction {
    #[default]
    Fail,
    KeepBoth,
    ReplaceExisting {
        replace_target_id: VersionTargetId,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MoveTargetRequest {
    pub version_target_id: VersionTargetId,
    pub dest_library_id: LibraryId,
    pub dest_root_folder_id: RootFolderId,
    #[serde(default)]
    pub dest_folder_path: Option<String>,
    #[serde(default)]
    pub new_label: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_double_option"
    )]
    pub new_edition: Option<Option<String>>,
    #[serde(default)]
    pub new_tag_ids: Option<Vec<TagId>>,
    #[serde(default = "default_true_bool")]
    pub move_files: bool,
    #[serde(default)]
    pub collision_action: MoveCollisionAction,
    #[serde(default)]
    pub routing_mode: Option<RoutingMode>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_double_option"
    )]
    pub routed_by_rule_id: Option<Option<RoutingRuleId>>,
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

fn default_true_bool() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MoveTargetResult {
    pub version_target_id: VersionTargetId,
    pub old_library_id: LibraryId,
    pub new_library_id: LibraryId,
    pub old_root_folder_id: RootFolderId,
    pub new_root_folder_id: RootFolderId,
    pub old_folder_path: String,
    pub new_folder_path: String,
    pub label: String,
    pub files_moved: usize,
    pub replaced_target_id: Option<VersionTargetId>,
}

#[derive(Debug, Clone, Default)]
pub struct TargetListFilter {
    pub library_id: Option<LibraryId>,
    pub media_item_id: Option<MediaItemId>,
    pub monitored: Option<bool>,
    pub wanted_missing: bool,
    pub wanted_cutoff: bool,
    pub tag_id: Option<TagId>,
    pub quality_profile_id: Option<QualityProfileId>,
}

#[derive(Debug, Clone, Default)]
pub struct BulkUpdateTargetsInput {
    pub target_ids: Vec<VersionTargetId>,
    pub label: Option<String>,
    pub monitored: Option<bool>,
    pub monitor_preset: Option<MonitorPreset>,
    pub monitor_new_items: Option<MonitorNewItems>,
    pub use_season_folders: Option<bool>,
    pub quality_profile_id: Option<Option<QualityProfileId>>,
    pub root_folder_id: Option<RootFolderId>,
    pub minimum_availability: Option<MinimumAvailability>,
    pub add_tag_ids: Vec<TagId>,
    pub remove_tag_ids: Vec<TagId>,
}

#[derive(Debug, Clone)]
pub struct UpsertMediaFileInput {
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
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportExclusionView {
    pub id: ImportExclusionId,
    pub media_type: MediaType,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub title: String,
    pub year: Option<i32>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct AddImportExclusionInput {
    pub media_type: MediaType,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub title: String,
    pub year: Option<i32>,
}

#[derive(Debug, Clone, Default)]
pub struct MediaFileListFilter {
    pub media_item_id: Option<MediaItemId>,
    pub version_target_id: Option<VersionTargetId>,
    pub episode_id: Option<EpisodeId>,
    pub library_id: Option<LibraryId>,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateMediaFileInput {
    pub quality_tier: Option<Option<String>>,
    pub quality_source: Option<Option<String>>,
    pub resolution: Option<Option<String>>,
    pub edition: Option<Option<String>>,
    pub release_group: Option<Option<String>>,
    pub audio_languages: Option<Option<String>>,
    pub subtitle_languages: Option<Option<String>>,
}


