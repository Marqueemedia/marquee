//! DTOs, inputs, and settings types for library routing rules and reconciliation.
//!
//! Owns `VersionsSettings`, `RoutingRuleView`, `CreateRoutingRuleInput`, `UpdateRoutingRuleInput`,
//! `EvaluateRoutingInput`/`EvaluateRoutingOutput`, and reconcile preview/apply payloads. Does *not*
//! own pure condition evaluation types (`marquee_domain`) or DB queries (`routing::{rules,evaluate}`).
//! Invariants: `RoutingRuleView::to_spec` provides a lossless projection into domain rule matching.

use chrono::{DateTime, Utc};
use marquee_domain::{
    CollisionAssessment, CollisionLevel, GenreId, HdrMatchMode, ImportConflictPolicy, LibraryId,
    MediaItemId, MediaType, QualityProfileId, RootFolderId, RoutingConditions,
    RoutingEvaluationResult, RoutingMode, RoutingRuleId, RoutingRuleSpec, RoutingStage,
    SiblingTargetInfo, TagId, VersionFolderLayout, VersionTargetId,
};
use serde::{Deserialize, Serialize};

use crate::targets::MoveCollisionAction;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VersionsSettings {
    #[serde(default = "default_folder_layout")]
    pub folder_layout: VersionFolderLayout,
    #[serde(default = "default_true")]
    pub default_label_from_library: bool,
}

fn default_folder_layout() -> VersionFolderLayout {
    VersionFolderLayout::SharedFolder
}

fn default_true() -> bool {
    true
}

impl Default for VersionsSettings {
    fn default() -> Self {
        Self {
            folder_layout: VersionFolderLayout::SharedFolder,
            default_label_from_library: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub(super) struct ScalarConditionsJson {
    #[serde(default)]
    pub(super) resolutions: Vec<String>,
    #[serde(default = "default_hdr_mode")]
    pub(super) hdr_mode: HdrMatchMode,
    #[serde(default)]
    pub(super) hdr_formats: Vec<String>,
    #[serde(default)]
    pub(super) content_ratings: Vec<String>,
    #[serde(default)]
    pub(super) original_languages: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) edition_regex: Option<String>,
}

fn default_hdr_mode() -> HdrMatchMode {
    HdrMatchMode::Any
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutingRuleView {
    pub id: RoutingRuleId,
    pub name: String,
    pub priority: i32,
    pub enabled: bool,
    pub media_type: MediaType,
    pub target_library_id: LibraryId,
    pub target_library_name: String,
    pub target_root_folder_id: RootFolderId,
    pub target_root_folder_path: String,
    pub default_label: Option<String>,
    pub conditions: RoutingConditions,
    pub relocate_on_import: bool,
    pub auto_move_on_retag: bool,
    pub import_conflict_policy: ImportConflictPolicy,
    pub apply_to_unified_arr: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl RoutingRuleView {
    pub fn to_spec(&self) -> RoutingRuleSpec {
        RoutingRuleSpec {
            id: self.id,
            name: self.name.clone(),
            priority: self.priority,
            enabled: self.enabled,
            media_type: self.media_type,
            target_library_id: self.target_library_id,
            target_root_folder_id: self.target_root_folder_id,
            default_label: self.default_label.clone(),
            conditions: self.conditions.clone(),
            relocate_on_import: self.relocate_on_import,
            auto_move_on_retag: self.auto_move_on_retag,
            import_conflict_policy: self.import_conflict_policy,
            apply_to_unified_arr: self.apply_to_unified_arr,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CreateRoutingRuleInput {
    pub name: String,
    pub priority: Option<i32>,
    pub enabled: bool,
    pub media_type: MediaType,
    pub target_library_id: LibraryId,
    pub target_root_folder_id: RootFolderId,
    pub default_label: Option<String>,
    pub conditions: RoutingConditions,
    pub relocate_on_import: bool,
    pub auto_move_on_retag: bool,
    pub import_conflict_policy: ImportConflictPolicy,
    pub apply_to_unified_arr: bool,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateRoutingRuleInput {
    pub name: Option<String>,
    pub priority: Option<i32>,
    pub enabled: Option<bool>,
    pub media_type: Option<MediaType>,
    pub target_library_id: Option<LibraryId>,
    pub target_root_folder_id: Option<RootFolderId>,
    pub default_label: Option<Option<String>>,
    pub conditions: Option<RoutingConditions>,
    pub relocate_on_import: Option<bool>,
    pub auto_move_on_retag: Option<bool>,
    pub import_conflict_policy: Option<ImportConflictPolicy>,
    pub apply_to_unified_arr: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct EvaluateRoutingInput {
    pub stage: RoutingStage,
    pub media_type: MediaType,
    pub media_item_id: Option<MediaItemId>,
    pub moving_target_id: Option<VersionTargetId>,
    pub tag_ids: Vec<TagId>,
    pub genre_ids: Vec<GenreId>,
    pub quality_profile_id: Option<QualityProfileId>,
    pub has_file: bool,
    pub file_resolution: Option<String>,
    pub file_hdr_format: Option<String>,
    pub content_rating: Option<String>,
    pub original_language: Option<String>,
    pub edition: Option<String>,
    pub proposed_folder_path: Option<String>,
    pub proposed_label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvaluateRoutingOutput {
    pub evaluation: RoutingEvaluationResult,
    pub target_library_name: Option<String>,
    pub target_root_folder_path: Option<String>,
    pub resolved_label: Option<String>,
    pub folder_layout: VersionFolderLayout,
    pub existing_siblings: Vec<SiblingTargetInfo>,
    pub collision: Option<CollisionAssessment>,
}

#[derive(Debug, Clone, Default)]
pub struct ReconcilePreviewFilter {
    pub library_id: Option<LibraryId>,
    pub media_type: Option<MediaType>,
    pub include_pinned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReconcileItemPreview {
    pub version_target_id: VersionTargetId,
    pub media_item_id: MediaItemId,
    pub title: String,
    pub year: Option<i32>,
    pub media_type: MediaType,
    pub routing_mode: RoutingMode,
    pub current_library_id: LibraryId,
    pub current_library_name: String,
    pub current_root_folder_id: RootFolderId,
    pub current_root_folder_path: String,
    pub current_folder_path: String,
    pub current_label: String,
    pub matched_rule_id: RoutingRuleId,
    pub matched_rule_name: String,
    pub dest_library_id: LibraryId,
    pub dest_library_name: String,
    pub dest_root_folder_id: RootFolderId,
    pub dest_root_folder_path: String,
    pub suggested_label: Option<String>,
    pub suggested_folder_path: Option<String>,
    pub file_count: i32,
    pub total_size_bytes: i64,
    pub best_resolution: Option<String>,
    pub best_hdr: Option<String>,
    pub collision: CollisionAssessment,
    pub existing_siblings: Vec<SiblingTargetInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReconcileApplyItem {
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
    #[serde(default)]
    pub routed_by_rule_id: Option<RoutingRuleId>,
    #[serde(default)]
    pub collision_action: MoveCollisionAction,
    #[serde(default = "default_true")]
    pub move_files: bool,
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReconcileItemError {
    pub version_target_id: VersionTargetId,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ReconcileApplyReport {
    pub moved: usize,
    pub replaced: usize,
    pub skipped: usize,
    pub errors: Vec<ReconcileItemError>,
}

/// Optional suggestion returned when a target's tags/profile/edition change and a routing rule
/// now recommends a different library/root folder.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutingSuggestion {
    pub matched_rule_id: RoutingRuleId,
    pub matched_rule_name: String,
    pub dest_library_id: LibraryId,
    pub dest_library_name: String,
    pub dest_root_folder_id: RootFolderId,
    pub dest_root_folder_path: String,
    pub suggested_label: Option<String>,
    pub suggested_folder_path: Option<String>,
    pub collision_level: CollisionLevel,
    pub auto_move_job_id: Option<marquee_domain::JobId>,
}
