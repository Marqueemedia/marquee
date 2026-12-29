//! Pure library routing specifications, evaluation DTOs, and collision models.
//!
//! Owns `RoutingConditions`, `RoutingRuleSpec`, `RoutingEvalContext`, `RuleEvaluationTrace`,
//! `RoutingEvaluationResult`, `SiblingTargetInfo`, `CollisionAssessment`, and re-exports from
//! `evaluate` and `collision`. Does *not* own DB storage or file moves (`marquee-core::routing`).
//! Invariants: empty conditions fail closed (never match as catch-all); pure logic with zero I/O.

mod collision;
mod evaluate;
#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::enums::{
    CollisionLevel, HdrMatchMode, ImportConflictPolicy, MediaType, RoutingStage,
};
use crate::ids::{
    GenreId, LibraryId, QualityProfileId, RootFolderId, RoutingRuleId, TagId, VersionTargetId,
};

pub use collision::{
    assess_target_collision, resolve_proposed_label, sanitize_folder_segment,
};
pub use evaluate::{
    CompiledRoutingRuleset, EDITION_REGEX_MAX_LEN, EDITION_REGEX_SIZE_LIMIT,
    compile_edition_regex, evaluate_routing_rules, normalize_resolution_token,
    profile_strict_resolutions,
};

/// Scalar/value conditions stored in `library_routing_rules.conditions_json`
/// plus normalized reference conditions (`tag_ids`, `genre_ids`, `quality_profile_ids`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct RoutingConditions {
    #[serde(default)]
    pub tag_ids: Vec<TagId>,
    #[serde(default)]
    pub genre_ids: Vec<GenreId>,
    #[serde(default)]
    pub quality_profile_ids: Vec<QualityProfileId>,
    #[serde(default)]
    pub resolutions: Vec<String>,
    #[serde(default = "default_hdr_mode")]
    pub hdr_mode: HdrMatchMode,
    #[serde(default)]
    pub hdr_formats: Vec<String>,
    #[serde(default)]
    pub content_ratings: Vec<String>,
    #[serde(default)]
    pub original_languages: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edition_regex: Option<String>,
}

fn default_hdr_mode() -> HdrMatchMode {
    HdrMatchMode::Any
}

impl Default for RoutingConditions {
    fn default() -> Self {
        Self {
            tag_ids: Vec::new(),
            genre_ids: Vec::new(),
            quality_profile_ids: Vec::new(),
            resolutions: Vec::new(),
            hdr_mode: HdrMatchMode::Any,
            hdr_formats: Vec::new(),
            content_ratings: Vec::new(),
            original_languages: Vec::new(),
            edition_regex: None,
        }
    }
}

impl RoutingConditions {
    /// Returns `true` if no condition is configured.
    ///
    /// Rules with empty conditions fail closed during evaluation (`skipped_reason: "empty_conditions"`)
    /// so deleting a referenced tag, genre, or quality profile never turns a rule into a catch-all.
    pub fn is_empty(&self) -> bool {
        self.tag_ids.is_empty()
            && self.genre_ids.is_empty()
            && self.quality_profile_ids.is_empty()
            && self.resolutions.is_empty()
            && self.hdr_mode == HdrMatchMode::Any
            && self.hdr_formats.is_empty()
            && self.content_ratings.is_empty()
            && self.original_languages.is_empty()
            && self
                .edition_regex
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
    }
}

/// Pure specification of a persisted library routing rule.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct RoutingRuleSpec {
    pub id: RoutingRuleId,
    pub name: String,
    pub priority: i32,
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

/// Input context evaluated against ordered `RoutingRuleSpec`s.
#[derive(Debug, Clone)]
pub struct RoutingEvalContext<'a> {
    pub stage: RoutingStage,
    pub media_type: MediaType,
    pub tag_ids: &'a [TagId],
    pub genre_ids: &'a [GenreId],
    pub quality_profile_id: Option<QualityProfileId>,
    /// Strict allowed resolutions derived via [`profile_strict_resolutions`].
    pub profile_strict_resolutions: &'a [String],
    /// Whether a concrete media file is being evaluated (true on Import, or Reconcile when a file exists).
    pub has_file: bool,
    pub file_resolution: Option<&'a str>,
    pub file_hdr_format: Option<&'a str>,
    pub content_rating: Option<&'a str>,
    pub original_language: Option<&'a str>,
    pub edition: Option<&'a str>,
}

/// Per-rule evaluation trace returned for the Live Simulator and debugging.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct RuleEvaluationTrace {
    pub rule_id: RoutingRuleId,
    pub rule_name: String,
    pub priority: i32,
    pub enabled: bool,
    pub matched: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped_reason: Option<String>,
    #[serde(default)]
    pub failed_conditions: Vec<String>,
}

/// Result of evaluating a set of routing rules against a [`RoutingEvalContext`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct RoutingEvaluationResult {
    pub matched_rule_id: Option<RoutingRuleId>,
    pub matched_rule_name: Option<String>,
    pub target_library_id: Option<LibraryId>,
    pub target_root_folder_id: Option<RootFolderId>,
    pub default_label: Option<String>,
    pub relocate_on_import: bool,
    pub auto_move_on_retag: bool,
    pub import_conflict_policy: Option<ImportConflictPolicy>,
    pub apply_to_unified_arr: bool,
    pub trace: Vec<RuleEvaluationTrace>,
}

/// Summary of an existing sibling target in the destination library used for collision checks.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct SiblingTargetInfo {
    pub version_target_id: VersionTargetId,
    pub root_folder_id: RootFolderId,
    pub folder_path: String,
    pub label: String,
    pub edition: Option<String>,
}

/// Result of classifying whether placing/moving a target into a destination library collides
/// with existing sibling targets.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct CollisionAssessment {
    pub level: CollisionLevel,
    pub colliding_target_ids: Vec<VersionTargetId>,
    pub suggested_label: Option<String>,
    pub suggested_folder_path: Option<String>,
}
