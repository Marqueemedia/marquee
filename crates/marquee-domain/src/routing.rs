//! Pure library routing rule evaluation, edition-regex compilation, and version collision detection.
//!
//! Owns `RoutingConditions`, `RoutingRuleSpec`, `CompiledRoutingRuleset`, `RoutingEvalContext`,
//! `evaluate_routing_rules`, `assess_target_collision`, and `compile_edition_regex`. Does *not*
//! own routing rule DB storage or file moves (`marquee-core::routing`).
//! Invariants: empty conditions fail closed (never match as catch-all), and `edition_regex` enforces length/DFA DoS caps.

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::enums::{
    CollisionLevel, HdrMatchMode, ImportConflictPolicy, MediaType, RoutingStage,
    VersionFolderLayout,
};
use crate::ids::{
    GenreId, LibraryId, QualityProfileId, RootFolderId, RoutingRuleId, TagId, VersionTargetId,
};
use crate::quality::QualityProfile;

/// Maximum character length allowed for user-supplied `edition_regex` patterns.
pub const EDITION_REGEX_MAX_LEN: usize = 256;

/// Compiled NFA/DFA size limit for `edition_regex` to guard against regex DoS.
pub const EDITION_REGEX_SIZE_LIMIT: usize = 64 * 1024;

/// Compile a routing rule's `edition_regex` with bounded length and memory limits.
pub fn compile_edition_regex(pattern: &str) -> Result<Regex, String> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return Err("edition_regex must not be empty".to_string());
    }
    if trimmed.chars().count() > EDITION_REGEX_MAX_LEN {
        return Err(format!(
            "edition_regex exceeds maximum length of {EDITION_REGEX_MAX_LEN} characters"
        ));
    }
    RegexBuilder::new(trimmed)
        .case_insensitive(true)
        .size_limit(EDITION_REGEX_SIZE_LIMIT)
        .dfa_size_limit(EDITION_REGEX_SIZE_LIMIT)
        .build()
        .map_err(|e| format!("invalid edition_regex: {e}"))
}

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

/// Normalize a quality tier name or resolution token to a canonical resolution string
/// (`"2160p"`, `"1080p"`, `"720p"`, `"SD"`). Returns `None` for unrecognized tokens.
pub fn normalize_resolution_token(raw: &str) -> Option<&'static str> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    if matches!(lower.as_str(), "4320p" | "8k" | "2160p" | "4k" | "uhd")
        || lower.ends_with("-2160p")
        || lower.ends_with("-4320p")
    {
        return Some("2160p");
    }
    if matches!(lower.as_str(), "1080p" | "1080i" | "fhd")
        || lower.ends_with("-1080p")
        || lower.ends_with("-1080i")
    {
        return Some("1080p");
    }
    if matches!(lower.as_str(), "720p" | "720i" | "hd")
        || lower.ends_with("-720p")
        || lower.ends_with("-720i")
    {
        return Some("720p");
    }
    if matches!(
        lower.as_str(),
        "sd" | "480p" | "480i" | "576p" | "576i" | "telesync" | "cam" | "dvd"
    ) || lower.ends_with("-480p")
        || lower.ends_with("-480i")
        || lower.ends_with("-576p")
        || lower.ends_with("-576i")
        || lower.ends_with("-sd")
    {
        return Some("SD");
    }
    None
}

/// Derive the canonical set of allowed resolutions for a [`QualityProfile`].
///
/// Inspects every allowed `QualityTierConfig` in `profile.qualities` (used by both
/// simple-mode and advanced-mode profiles). `Telesync` and `CAM` map to `"SD"`.
/// Returns an empty `Vec` if no tiers are allowed or if any allowed tier has an
/// unrecognized resolution (preventing false strict resolution matches).
pub fn profile_strict_resolutions(profile: &QualityProfile) -> Vec<String> {
    let mut has_2160 = false;
    let mut has_1080 = false;
    let mut has_720 = false;
    let mut has_sd = false;
    let mut any_allowed = false;

    for tier in &profile.qualities {
        if !tier.allowed {
            continue;
        }
        any_allowed = true;
        match normalize_resolution_token(&tier.name) {
            Some("2160p") => has_2160 = true,
            Some("1080p") => has_1080 = true,
            Some("720p") => has_720 = true,
            Some("SD") => has_sd = true,
            _ => return Vec::new(),
        }
    }

    if !any_allowed {
        return Vec::new();
    }

    let mut out = Vec::with_capacity(4);
    if has_2160 {
        out.push("2160p".to_string());
    }
    if has_1080 {
        out.push("1080p".to_string());
    }
    if has_720 {
        out.push("720p".to_string());
    }
    if has_sd {
        out.push("SD".to_string());
    }
    out
}

fn is_file_hdr(file_hdr_format: Option<&str>) -> bool {
    let Some(raw) = file_hdr_format.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    !raw.eq_ignore_ascii_case("sdr")
}

fn file_matches_hdr_token(file_hdr_format: &str, expected_token: &str) -> bool {
    let actual = file_hdr_format.trim().to_ascii_lowercase();
    let expected = expected_token.trim().to_ascii_lowercase();
    if actual.is_empty() || expected.is_empty() {
        return false;
    }

    // Match canonical HDR format families against composite strings such as "DV HDR10+" or "DV HDR10".
    match expected.as_str() {
        "dv" | "dolby vision" | "dovi" => {
            actual.contains("dv") || actual.contains("dolby vision") || actual.contains("dovi")
        }
        "hdr10+" | "hdr10plus" => actual.contains("hdr10+") || actual.contains("hdr10plus"),
        "hdr10" => actual.contains("hdr10"),
        "hlg" => actual.contains("hlg"),
        "hdr" => {
            actual != "sdr"
                && (actual.contains("hdr")
                    || actual.contains("dv")
                    || actual.contains("dolby vision")
                    || actual.contains("dovi")
                    || actual.contains("hlg"))
        }
        "sdr" => actual == "sdr",
        other => actual == other || actual.contains(other),
    }
}

fn original_language_matches(actual: &str, expected: &str) -> bool {
    let actual_trimmed = actual.trim();
    let expected_trimmed = expected.trim();
    if actual_trimmed.is_empty() || expected_trimmed.is_empty() {
        return false;
    }
    if actual_trimmed.eq_ignore_ascii_case(expected_trimmed) {
        return true;
    }
    match (
        crate::quality::normalize_language_code_or_name(actual_trimmed),
        crate::quality::normalize_language_code_or_name(expected_trimmed),
    ) {
        (Some(a), Some(e)) => a.eq_ignore_ascii_case(e),
        (Some(a), None) => a.eq_ignore_ascii_case(expected_trimmed),
        (None, Some(e)) => actual_trimmed.eq_ignore_ascii_case(e),
        (None, None) => false,
    }
}

struct CompiledRoutingRule {
    spec: RoutingRuleSpec,
    allowed_resolutions: Vec<&'static str>,
    edition_regex: Option<Result<Regex, ()>>,
}

/// Pre-compiled routing ruleset ordered deterministically by `(priority ASC, id ASC)`.
///
/// Pre-compiles each rule's `edition_regex` and normalizes `resolutions` once so bulk
/// reconciliation (`preview_reconcile`) avoids recompiling regexes per target.
pub struct CompiledRoutingRuleset {
    rules: Vec<CompiledRoutingRule>,
}

impl CompiledRoutingRuleset {
    pub fn compile(mut rules: Vec<RoutingRuleSpec>) -> Self {
        rules.sort_by_key(|r| (r.priority, r.id));
        let compiled = rules
            .into_iter()
            .map(|spec| {
                let allowed_resolutions = spec
                    .conditions
                    .resolutions
                    .iter()
                    .filter_map(|r| normalize_resolution_token(r))
                    .collect();
                let edition_regex = spec
                    .conditions
                    .edition_regex
                    .as_deref()
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .map(|p| compile_edition_regex(p).map_err(|_| ()));
                CompiledRoutingRule {
                    spec,
                    allowed_resolutions,
                    edition_regex,
                }
            })
            .collect();
        Self { rules: compiled }
    }

    pub fn evaluate(&self, ctx: &RoutingEvalContext<'_>) -> RoutingEvaluationResult {
        evaluate_compiled_rules(&self.rules, ctx)
    }
}

fn evaluate_compiled_rules(
    rules: &[CompiledRoutingRule],
    ctx: &RoutingEvalContext<'_>,
) -> RoutingEvaluationResult {
    let mut winner: Option<&RoutingRuleSpec> = None;
    let mut trace = Vec::with_capacity(rules.len());
    let file_resolution = ctx.file_resolution.map(str::trim).filter(|s| !s.is_empty());
    let file_hdr_format = ctx.file_hdr_format.map(str::trim).filter(|s| !s.is_empty());
    let file_present = ctx.has_file || file_resolution.is_some() || file_hdr_format.is_some();

    for entry in rules {
        let rule = &entry.spec;
        if !rule.enabled {
            trace.push(RuleEvaluationTrace {
                rule_id: rule.id,
                rule_name: rule.name.clone(),
                priority: rule.priority,
                enabled: false,
                matched: false,
                skipped_reason: Some("disabled".to_string()),
                failed_conditions: Vec::new(),
            });
            continue;
        }

        if rule.media_type != ctx.media_type {
            trace.push(RuleEvaluationTrace {
                rule_id: rule.id,
                rule_name: rule.name.clone(),
                priority: rule.priority,
                enabled: true,
                matched: false,
                skipped_reason: Some("media_type_mismatch".to_string()),
                failed_conditions: Vec::new(),
            });
            continue;
        }

        // Fail closed if a rule has no configured conditions (for example, after CASCADE
        // deletes the sole referenced tag, genre, or quality profile).
        if rule.conditions.is_empty() {
            trace.push(RuleEvaluationTrace {
                rule_id: rule.id,
                rule_name: rule.name.clone(),
                priority: rule.priority,
                enabled: true,
                matched: false,
                skipped_reason: Some("empty_conditions".to_string()),
                failed_conditions: Vec::new(),
            });
            continue;
        }

        let mut failed: Vec<String> = Vec::new();
        let cond = &rule.conditions;

        // 1. Tags (OR within list)
        if !cond.tag_ids.is_empty() && !cond.tag_ids.iter().any(|t| ctx.tag_ids.contains(t)) {
            failed.push("tag_ids".to_string());
        }

        // 2. Genres (OR within list)
        if !cond.genre_ids.is_empty() && !cond.genre_ids.iter().any(|g| ctx.genre_ids.contains(g)) {
            failed.push("genre_ids".to_string());
        }

        // 3. Quality profiles (OR within list)
        if !cond.quality_profile_ids.is_empty() {
            let ok = ctx
                .quality_profile_id
                .is_some_and(|pid| cond.quality_profile_ids.contains(&pid));
            if !ok {
                failed.push("quality_profile_ids".to_string());
            }
        }

        // 4. Resolutions (file resolution if known, else strict profile resolution subset)
        if !cond.resolutions.is_empty() {
            let ok = if entry.allowed_resolutions.is_empty() {
                false
            } else if let Some(file_res) = file_resolution {
                normalize_resolution_token(file_res)
                    .is_some_and(|norm| entry.allowed_resolutions.contains(&norm))
            } else if !ctx.profile_strict_resolutions.is_empty() {
                ctx.profile_strict_resolutions.iter().all(|prof_res| {
                    normalize_resolution_token(prof_res)
                        .is_some_and(|norm| entry.allowed_resolutions.contains(&norm))
                })
            } else {
                false
            };

            if !ok {
                failed.push("resolutions".to_string());
            }
        }

        // 5. HDR mode (requires a file context so Add/Retag without a file never mis-fires SdrOnly)
        match cond.hdr_mode {
            HdrMatchMode::Any => {}
            HdrMatchMode::HdrOnly => {
                if !file_present || !is_file_hdr(file_hdr_format) {
                    failed.push("hdr_mode".to_string());
                }
            }
            HdrMatchMode::SdrOnly => {
                if !file_present || is_file_hdr(file_hdr_format) {
                    failed.push("hdr_mode".to_string());
                }
            }
        }

        // 6. Specific HDR formats (OR within list; supports "SDR" when file has no HDR metadata)
        if !cond.hdr_formats.is_empty() {
            let ok = if !file_present {
                false
            } else if let Some(actual) = file_hdr_format {
                cond.hdr_formats
                    .iter()
                    .any(|expected| file_matches_hdr_token(actual, expected))
            } else {
                cond.hdr_formats
                    .iter()
                    .any(|expected| expected.trim().eq_ignore_ascii_case("sdr"))
            };
            if !ok {
                failed.push("hdr_formats".to_string());
            }
        }

        // 7. Content ratings (case-insensitive exact match)
        if !cond.content_ratings.is_empty() {
            let ok = ctx.content_rating.map(str::trim).is_some_and(|actual| {
                !actual.is_empty()
                    && cond
                        .content_ratings
                        .iter()
                        .any(|r| r.trim().eq_ignore_ascii_case(actual))
            });
            if !ok {
                failed.push("content_ratings".to_string());
            }
        }

        // 8. Original languages (ISO-639 / BCP-47 normalized, fallback to CI exact match)
        if !cond.original_languages.is_empty() {
            let ok = ctx.original_language.map(str::trim).is_some_and(|actual| {
                !actual.is_empty()
                    && cond
                        .original_languages
                        .iter()
                        .any(|l| original_language_matches(actual, l))
            });
            if !ok {
                failed.push("original_languages".to_string());
            }
        }

        // 9. Edition regex (pre-compiled; short-circuits when edition is absent/blank)
        if let Some(ref compiled_re) = entry.edition_regex {
            let ok = match ctx.edition.map(str::trim).filter(|ed| !ed.is_empty()) {
                Some(ed) => match compiled_re {
                    Ok(re) => re.is_match(ed),
                    Err(()) => false,
                },
                None => false,
            };
            if !ok {
                failed.push("edition_regex".to_string());
            }
        }

        let matched = failed.is_empty();
        if matched && winner.is_none() {
            winner = Some(rule);
        }

        trace.push(RuleEvaluationTrace {
            rule_id: rule.id,
            rule_name: rule.name.clone(),
            priority: rule.priority,
            enabled: true,
            matched,
            skipped_reason: None,
            failed_conditions: failed,
        });
    }

    match winner {
        Some(rule) => RoutingEvaluationResult {
            matched_rule_id: Some(rule.id),
            matched_rule_name: Some(rule.name.clone()),
            target_library_id: Some(rule.target_library_id),
            target_root_folder_id: Some(rule.target_root_folder_id),
            default_label: rule.default_label.clone(),
            relocate_on_import: rule.relocate_on_import,
            auto_move_on_retag: rule.auto_move_on_retag,
            import_conflict_policy: Some(rule.import_conflict_policy),
            apply_to_unified_arr: rule.apply_to_unified_arr,
            trace,
        },
        None => RoutingEvaluationResult {
            matched_rule_id: None,
            matched_rule_name: None,
            target_library_id: None,
            target_root_folder_id: None,
            default_label: None,
            relocate_on_import: false,
            auto_move_on_retag: false,
            import_conflict_policy: None,
            apply_to_unified_arr: false,
            trace,
        },
    }
}

/// Evaluate routing rules in deterministic `(priority ASC, id ASC)` order.
///
/// The first matching enabled rule for `ctx.media_type` wins; all rules are
/// included in `trace` so callers (such as the Live Simulator) can explain
/// why each rule matched, was skipped, or failed specific conditions.
pub fn evaluate_routing_rules(
    rules: &[RoutingRuleSpec],
    ctx: &RoutingEvalContext<'_>,
) -> RoutingEvaluationResult {
    let mut ordered: Vec<&RoutingRuleSpec> = rules.iter().collect();
    ordered.sort_by_key(|r| (r.priority, r.id));

    let mut winner: Option<&RoutingRuleSpec> = None;
    let mut trace = Vec::with_capacity(ordered.len());
    let file_resolution = ctx.file_resolution.map(str::trim).filter(|s| !s.is_empty());
    let file_hdr_format = ctx.file_hdr_format.map(str::trim).filter(|s| !s.is_empty());
    let file_present = ctx.has_file || file_resolution.is_some() || file_hdr_format.is_some();

    for rule in ordered {
        if !rule.enabled {
            trace.push(RuleEvaluationTrace {
                rule_id: rule.id,
                rule_name: rule.name.clone(),
                priority: rule.priority,
                enabled: false,
                matched: false,
                skipped_reason: Some("disabled".to_string()),
                failed_conditions: Vec::new(),
            });
            continue;
        }

        if rule.media_type != ctx.media_type {
            trace.push(RuleEvaluationTrace {
                rule_id: rule.id,
                rule_name: rule.name.clone(),
                priority: rule.priority,
                enabled: true,
                matched: false,
                skipped_reason: Some("media_type_mismatch".to_string()),
                failed_conditions: Vec::new(),
            });
            continue;
        }

        if rule.conditions.is_empty() {
            trace.push(RuleEvaluationTrace {
                rule_id: rule.id,
                rule_name: rule.name.clone(),
                priority: rule.priority,
                enabled: true,
                matched: false,
                skipped_reason: Some("empty_conditions".to_string()),
                failed_conditions: Vec::new(),
            });
            continue;
        }

        let mut failed: Vec<String> = Vec::new();
        let cond = &rule.conditions;

        // 1. Tags (OR within list)
        if !cond.tag_ids.is_empty() && !cond.tag_ids.iter().any(|t| ctx.tag_ids.contains(t)) {
            failed.push("tag_ids".to_string());
        }

        // 2. Genres (OR within list)
        if !cond.genre_ids.is_empty() && !cond.genre_ids.iter().any(|g| ctx.genre_ids.contains(g)) {
            failed.push("genre_ids".to_string());
        }

        // 3. Quality profiles (OR within list)
        if !cond.quality_profile_ids.is_empty() {
            let ok = ctx
                .quality_profile_id
                .is_some_and(|pid| cond.quality_profile_ids.contains(&pid));
            if !ok {
                failed.push("quality_profile_ids".to_string());
            }
        }

        // 4. Resolutions (file resolution if known, else strict profile resolution subset)
        if !cond.resolutions.is_empty() {
            let allowed_res: Vec<&'static str> = cond
                .resolutions
                .iter()
                .filter_map(|r| normalize_resolution_token(r))
                .collect();

            let ok = if allowed_res.is_empty() {
                false
            } else if let Some(file_res) = file_resolution {
                normalize_resolution_token(file_res)
                    .is_some_and(|norm| allowed_res.contains(&norm))
            } else if !ctx.profile_strict_resolutions.is_empty() {
                ctx.profile_strict_resolutions.iter().all(|prof_res| {
                    normalize_resolution_token(prof_res)
                        .is_some_and(|norm| allowed_res.contains(&norm))
                })
            } else {
                false
            };

            if !ok {
                failed.push("resolutions".to_string());
            }
        }

        // 5. HDR mode (requires a file context so Add/Retag without a file never mis-fires SdrOnly)
        match cond.hdr_mode {
            HdrMatchMode::Any => {}
            HdrMatchMode::HdrOnly => {
                if !file_present || !is_file_hdr(file_hdr_format) {
                    failed.push("hdr_mode".to_string());
                }
            }
            HdrMatchMode::SdrOnly => {
                if !file_present || is_file_hdr(file_hdr_format) {
                    failed.push("hdr_mode".to_string());
                }
            }
        }

        // 6. Specific HDR formats (OR within list; supports "SDR" when file has no HDR metadata)
        if !cond.hdr_formats.is_empty() {
            let ok = if !file_present {
                false
            } else if let Some(actual) = file_hdr_format {
                cond.hdr_formats
                    .iter()
                    .any(|expected| file_matches_hdr_token(actual, expected))
            } else {
                cond.hdr_formats
                    .iter()
                    .any(|expected| expected.trim().eq_ignore_ascii_case("sdr"))
            };
            if !ok {
                failed.push("hdr_formats".to_string());
            }
        }

        // 7. Content ratings (case-insensitive exact match)
        if !cond.content_ratings.is_empty() {
            let ok = ctx.content_rating.map(str::trim).is_some_and(|actual| {
                !actual.is_empty()
                    && cond
                        .content_ratings
                        .iter()
                        .any(|r| r.trim().eq_ignore_ascii_case(actual))
            });
            if !ok {
                failed.push("content_ratings".to_string());
            }
        }

        // 8. Original languages (ISO-639 / BCP-47 normalized, fallback to CI exact match)
        if !cond.original_languages.is_empty() {
            let ok = ctx.original_language.map(str::trim).is_some_and(|actual| {
                !actual.is_empty()
                    && cond
                        .original_languages
                        .iter()
                        .any(|l| original_language_matches(actual, l))
            });
            if !ok {
                failed.push("original_languages".to_string());
            }
        }

        // 9. Edition regex (short-circuits before compilation when edition is absent/blank)
        if let Some(pattern) = cond
            .edition_regex
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            let ok = match ctx.edition.map(str::trim).filter(|ed| !ed.is_empty()) {
                Some(ed) => compile_edition_regex(pattern).is_ok_and(|re| re.is_match(ed)),
                None => false,
            };
            if !ok {
                failed.push("edition_regex".to_string());
            }
        }

        let matched = failed.is_empty();
        if matched && winner.is_none() {
            winner = Some(rule);
        }

        trace.push(RuleEvaluationTrace {
            rule_id: rule.id,
            rule_name: rule.name.clone(),
            priority: rule.priority,
            enabled: true,
            matched,
            skipped_reason: None,
            failed_conditions: failed,
        });
    }

    match winner {
        Some(rule) => RoutingEvaluationResult {
            matched_rule_id: Some(rule.id),
            matched_rule_name: Some(rule.name.clone()),
            target_library_id: Some(rule.target_library_id),
            target_root_folder_id: Some(rule.target_root_folder_id),
            default_label: rule.default_label.clone(),
            relocate_on_import: rule.relocate_on_import,
            auto_move_on_retag: rule.auto_move_on_retag,
            import_conflict_policy: Some(rule.import_conflict_policy),
            apply_to_unified_arr: rule.apply_to_unified_arr,
            trace,
        },
        None => RoutingEvaluationResult {
            matched_rule_id: None,
            matched_rule_name: None,
            target_library_id: None,
            target_root_folder_id: None,
            default_label: None,
            relocate_on_import: false,
            auto_move_on_retag: false,
            import_conflict_policy: None,
            apply_to_unified_arr: false,
            trace,
        },
    }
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

fn normalize_label(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "default".to_string()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

fn normalize_folder_path(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .trim_matches('/')
        .to_ascii_lowercase()
}

fn sanitize_folder_segment(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            _ => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "Version".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Classify collisions against existing sibling targets in the destination library and suggest
/// disambiguated label / folder path values according to `layout`.
pub fn assess_target_collision(
    existing_siblings: &[SiblingTargetInfo],
    moving_target_id: Option<VersionTargetId>,
    dest_root_folder_id: RootFolderId,
    proposed_folder_path: &str,
    proposed_label: &str,
    proposed_edition: Option<&str>,
    layout: VersionFolderLayout,
) -> CollisionAssessment {
    let siblings: Vec<&SiblingTargetInfo> = existing_siblings
        .iter()
        .filter(|s| moving_target_id.is_none_or(|id| s.version_target_id != id))
        .collect();

    if siblings.is_empty() {
        return CollisionAssessment {
            level: CollisionLevel::None,
            colliding_target_ids: Vec::new(),
            suggested_label: None,
            suggested_folder_path: None,
        };
    }

    let norm_label = normalize_label(proposed_label);
    let norm_folder = normalize_folder_path(proposed_folder_path);
    let norm_edition = proposed_edition
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(str::to_ascii_lowercase);

    let mut hard_collisions = Vec::new();
    for sibling in &siblings {
        let same_label = normalize_label(&sibling.label) == norm_label;
        let same_dir = sibling.root_folder_id == dest_root_folder_id
            && normalize_folder_path(&sibling.folder_path) == norm_folder;
        let sibling_edition = sibling
            .edition
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .map(str::to_ascii_lowercase);
        let same_edition = sibling_edition == norm_edition;

        let is_hard = match layout {
            VersionFolderLayout::SharedFolder => {
                // In shared_folder mode, coexisting in the same folder is valid as long as
                // labels are distinct (or editions distinguish them) and neither is an
                // undifferentiated duplicate "Default" label.
                same_label || (same_dir && norm_label == "default" && same_edition)
            }
            VersionFolderLayout::SeparateFolders => {
                // In separate_folders mode, each version in the same library must have both a
                // distinct label and a distinct folder path within the root folder.
                same_label || same_dir
            }
        };

        if is_hard {
            hard_collisions.push(sibling.version_target_id);
        }
    }

    let level = if hard_collisions.is_empty() {
        CollisionLevel::LibrarySibling
    } else {
        CollisionLevel::PathOrLabelCollision
    };

    // Compute a non-colliding suggested label when needed.
    let label_taken = |candidate: &str| {
        let c = normalize_label(candidate);
        siblings.iter().any(|s| normalize_label(&s.label) == c)
    };
    let trimmed_proposed = proposed_label.trim();
    let clean_edition = proposed_edition.map(str::trim).filter(|e| !e.is_empty());
    let base_label = if trimmed_proposed.is_empty() {
        clean_edition.unwrap_or("Default")
    } else {
        trimmed_proposed
    };
    let default_shared_collision = layout == VersionFolderLayout::SharedFolder
        && level == CollisionLevel::PathOrLabelCollision
        && normalize_label(base_label) == "default";
    let empty_proposed_with_edition_collision =
        trimmed_proposed.is_empty() && clean_edition.is_some() && !hard_collisions.is_empty();

    let suggested_label = if label_taken(base_label) || default_shared_collision {
        let mut candidate = None;
        if let Some(ed) = clean_edition {
            let ed_cand = if normalize_label(base_label) == "default" {
                ed.to_string()
            } else {
                format!("{base_label} ({ed})")
            };
            if !label_taken(&ed_cand) && normalize_label(&ed_cand) != "default" {
                candidate = Some(ed_cand);
            }
        }
        if candidate.is_none() {
            for n in 2..=99 {
                let numbered = format!("{base_label} ({n})");
                if !label_taken(&numbered) {
                    candidate = Some(numbered);
                    break;
                }
            }
        }
        candidate
    } else if empty_proposed_with_edition_collision {
        Some(base_label.to_string())
    } else {
        None
    };

    // Compute a non-colliding suggested folder path when using SeparateFolders.
    let suggested_folder_path = match layout {
        VersionFolderLayout::SharedFolder => None,
        VersionFolderLayout::SeparateFolders => {
            let dir_taken = |candidate: &str| {
                let norm = normalize_folder_path(candidate);
                siblings.iter().any(|s| {
                    s.root_folder_id == dest_root_folder_id
                        && normalize_folder_path(&s.folder_path) == norm
                })
            };
            if dir_taken(proposed_folder_path) {
                let base_dir = proposed_folder_path.trim().trim_end_matches(['/', '\\']);
                let suffix_token = if let Some(ed) =
                    proposed_edition.map(str::trim).filter(|e| !e.is_empty())
                {
                    format!("{{edition-{}}}", sanitize_folder_segment(ed))
                } else {
                    let effective_label = suggested_label.as_deref().unwrap_or(base_label);
                    format!("[{}]", sanitize_folder_segment(effective_label))
                };
                let first = format!("{base_dir} {suffix_token}");
                if !dir_taken(&first) {
                    Some(first)
                } else {
                    (2..=99)
                        .map(|n| format!("{base_dir} {suffix_token} ({n})"))
                        .find(|c| !dir_taken(c))
                }
            } else {
                None
            }
        }
    };

    CollisionAssessment {
        level,
        colliding_target_ids: if hard_collisions.is_empty() {
            siblings.iter().map(|s| s.version_target_id).collect()
        } else {
            hard_collisions
        },
        suggested_label,
        suggested_folder_path,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::quality::QualityTierConfig;

    fn make_profile(allowed_tiers: &[&str]) -> QualityProfile {
        QualityProfile {
            id: QualityProfileId::new(1),
            name: "Test".to_string(),
            media_type: MediaType::Movie.as_str().to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: allowed_tiers
                .first()
                .copied()
                .unwrap_or("WEBDL-1080p")
                .to_string(),
            cutoff_format_score: 0,
            min_format_score: 0,
            min_upgrade_increment: 1,
            qualities: allowed_tiers
                .iter()
                .map(|name| QualityTierConfig {
                    name: (*name).to_string(),
                    allowed: true,
                    min_mb_per_min: None,
                    max_mb_per_min: None,
                    preferred_mb_per_min: None,
                    group: None,
                })
                .collect(),
            format_scores: BTreeMap::new(),
            source: "manual".to_string(),
            external_id: None,
            simple_config: None,
        }
    }

    fn base_rule(id: i64, priority: i32, name: &str, lib_id: i64, rf_id: i64) -> RoutingRuleSpec {
        RoutingRuleSpec {
            id: RoutingRuleId::new(id),
            name: name.to_string(),
            priority,
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: LibraryId::new(lib_id),
            target_root_folder_id: RootFolderId::new(rf_id),
            default_label: Some(name.to_string()),
            conditions: RoutingConditions::default(),
            relocate_on_import: false,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        }
    }

    fn base_ctx() -> RoutingEvalContext<'static> {
        RoutingEvalContext {
            stage: RoutingStage::Add,
            media_type: MediaType::Movie,
            tag_ids: &[],
            genre_ids: &[],
            quality_profile_id: None,
            profile_strict_resolutions: &[],
            has_file: false,
            file_resolution: None,
            file_hdr_format: None,
            content_rating: None,
            original_language: None,
            edition: None,
        }
    }

    #[test]
    fn profile_strict_resolutions_extracts_canonical_tokens_and_rejects_unknown() {
        let uhd_only = make_profile(&["Remux-2160p", "Bluray-2160p", "WEBDL-2160p"]);
        assert_eq!(profile_strict_resolutions(&uhd_only), vec!["2160p"]);

        let mixed = make_profile(&["WEBDL-2160p", "WEBDL-1080p"]);
        assert_eq!(profile_strict_resolutions(&mixed), vec!["2160p", "1080p"]);

        let sd_tiers = make_profile(&["SD", "Telesync", "CAM"]);
        assert_eq!(profile_strict_resolutions(&sd_tiers), vec!["SD"]);

        let unknown = make_profile(&["WEBDL-2160p", "MysteryTier"]);
        assert!(profile_strict_resolutions(&unknown).is_empty());

        let empty = make_profile(&[]);
        assert!(profile_strict_resolutions(&empty).is_empty());
    }

    #[test]
    fn evaluate_respects_priority_and_deterministic_id_tiebreak() {
        let mut r1 = base_rule(10, 20, "4K Movies", 2, 20);
        r1.conditions.resolutions = vec!["2160p".into()];

        let mut r2 = base_rule(5, 10, "Kids Movies", 3, 30);
        r2.conditions.tag_ids = vec![TagId::new(7)];

        let mut r3 = base_rule(3, 10, "Kids Priority Tiebreak", 4, 40);
        r3.conditions.tag_ids = vec![TagId::new(7)];

        let tags = [TagId::new(7)];
        let prof_res = ["2160p".to_string()];
        let ctx = RoutingEvalContext {
            tag_ids: &tags,
            profile_strict_resolutions: &prof_res,
            ..base_ctx()
        };

        // Pass unsorted to prove evaluator sorts by (priority, id).
        let res = evaluate_routing_rules(&[r1, r2, r3], &ctx);
        assert_eq!(res.matched_rule_id, Some(RoutingRuleId::new(3)));
        assert_eq!(res.target_library_id, Some(LibraryId::new(4)));
        assert_eq!(res.trace.len(), 3);
        assert!(res.trace.iter().all(|t| t.matched));
    }

    #[test]
    fn resolution_matching_is_strict_for_profiles_and_exact_for_files() {
        let mut rule = base_rule(1, 10, "4K Only", 2, 20);
        rule.conditions.resolutions = vec!["2160p".into()];

        // Mixed 1080p+2160p profile must NOT match a 2160p-only rule at Add time.
        let mixed = ["2160p".to_string(), "1080p".to_string()];
        let add_ctx = RoutingEvalContext {
            stage: RoutingStage::Add,
            profile_strict_resolutions: &mixed,
            ..base_ctx()
        };
        let add_res = evaluate_routing_rules(std::slice::from_ref(&rule), &add_ctx);
        assert_eq!(add_res.matched_rule_id, None);
        assert_eq!(add_res.trace[0].failed_conditions, vec!["resolutions"]);

        // Once a 2160p file is actually imported, it DOES match.
        let import_ctx = RoutingEvalContext {
            stage: RoutingStage::Import,
            profile_strict_resolutions: &mixed,
            has_file: true,
            file_resolution: Some("2160p"),
            ..base_ctx()
        };
        let import_res = evaluate_routing_rules(&[rule], &import_ctx);
        assert_eq!(import_res.matched_rule_id, Some(RoutingRuleId::new(1)));
    }

    #[test]
    fn hdr_mode_and_formats_require_file_and_handle_composite_hdr_strings() {
        let mut hdr_rule = base_rule(1, 10, "4K DV", 2, 20);
        hdr_rule.conditions.hdr_mode = HdrMatchMode::HdrOnly;
        hdr_rule.conditions.hdr_formats = vec!["DV".into()];

        let mut sdr_rule = base_rule(2, 20, "SDR", 3, 30);
        sdr_rule.conditions.hdr_mode = HdrMatchMode::SdrOnly;

        // Without a file (Add stage), neither HdrOnly nor SdrOnly should match.
        let no_file = evaluate_routing_rules(&[hdr_rule.clone(), sdr_rule.clone()], &base_ctx());
        assert_eq!(no_file.matched_rule_id, None);

        // With a "DV HDR10+" file, hdr_rule matches.
        let dv_ctx = RoutingEvalContext {
            stage: RoutingStage::Import,
            has_file: true,
            file_resolution: Some("2160p"),
            file_hdr_format: Some("DV HDR10+"),
            ..base_ctx()
        };
        let dv_res = evaluate_routing_rules(&[hdr_rule.clone(), sdr_rule.clone()], &dv_ctx);
        assert_eq!(dv_res.matched_rule_id, Some(RoutingRuleId::new(1)));

        // With an SDR file (hdr_format = None, has_file = true), sdr_rule matches.
        let sdr_ctx = RoutingEvalContext {
            stage: RoutingStage::Import,
            has_file: true,
            file_resolution: Some("1080p"),
            file_hdr_format: None,
            ..base_ctx()
        };
        let sdr_res = evaluate_routing_rules(&[hdr_rule, sdr_rule], &sdr_ctx);
        assert_eq!(sdr_res.matched_rule_id, Some(RoutingRuleId::new(2)));
    }

    #[test]
    fn edition_regex_matches_case_insensitively_and_rejects_oversized_patterns() {
        let mut rule = base_rule(1, 10, "IMAX", 2, 20);
        rule.conditions.edition_regex = Some("imax|director'?s\\s+cut".into());

        let ctx = RoutingEvalContext {
            edition: Some("Director's Cut"),
            ..base_ctx()
        };
        let res = evaluate_routing_rules(std::slice::from_ref(&rule), &ctx);
        assert_eq!(res.matched_rule_id, Some(RoutingRuleId::new(1)));

        let too_long = "a".repeat(EDITION_REGEX_MAX_LEN + 1);
        assert!(compile_edition_regex(&too_long).is_err());

        // Pathological repetition exceeding size_limit must fail cleanly without panicking.
        let huge = "a{1000}{1000}";
        assert!(compile_edition_regex(huge).is_err());
    }

    #[test]
    fn disabled_and_wrong_media_type_rules_are_traced_as_skipped() {
        let mut disabled = base_rule(1, 10, "Disabled", 2, 20);
        disabled.enabled = false;

        let mut series_rule = base_rule(2, 20, "Series Rule", 3, 30);
        series_rule.media_type = MediaType::Series;

        let res = evaluate_routing_rules(&[disabled, series_rule], &base_ctx());
        assert_eq!(res.matched_rule_id, None);
        assert_eq!(res.trace[0].skipped_reason.as_deref(), Some("disabled"));
        assert_eq!(
            res.trace[1].skipped_reason.as_deref(),
            Some("media_type_mismatch")
        );
    }

    #[test]
    fn collision_assessment_respects_shared_vs_separate_folder_layout() {
        let sibling = SiblingTargetInfo {
            version_target_id: VersionTargetId::new(100),
            root_folder_id: RootFolderId::new(10),
            folder_path: "Inception (2010)".to_string(),
            label: "4K HDR".to_string(),
            edition: None,
        };

        // SharedFolder: distinct label in the same folder is a soft LibrarySibling, no new folder needed.
        let shared_distinct = assess_target_collision(
            std::slice::from_ref(&sibling),
            None,
            RootFolderId::new(10),
            "Inception (2010)",
            "4K SDR",
            None,
            VersionFolderLayout::SharedFolder,
        );
        assert_eq!(shared_distinct.level, CollisionLevel::LibrarySibling);
        assert_eq!(shared_distinct.suggested_label, None);
        assert_eq!(shared_distinct.suggested_folder_path, None);

        // SharedFolder: duplicate label is a hard PathOrLabelCollision with suggested label.
        let shared_dup = assess_target_collision(
            std::slice::from_ref(&sibling),
            None,
            RootFolderId::new(10),
            "Inception (2010)",
            "4K HDR",
            None,
            VersionFolderLayout::SharedFolder,
        );
        assert_eq!(shared_dup.level, CollisionLevel::PathOrLabelCollision);
        assert_eq!(shared_dup.suggested_label.as_deref(), Some("4K HDR (2)"));
        assert_eq!(shared_dup.suggested_folder_path, None);

        // SeparateFolders: even with a distinct label, sharing the same folder is a hard collision
        // and suggests a versioned folder path.
        let separate_same_dir = assess_target_collision(
            std::slice::from_ref(&sibling),
            None,
            RootFolderId::new(10),
            "Inception (2010)",
            "4K SDR",
            None,
            VersionFolderLayout::SeparateFolders,
        );
        assert_eq!(
            separate_same_dir.level,
            CollisionLevel::PathOrLabelCollision
        );
        assert_eq!(
            separate_same_dir.suggested_folder_path.as_deref(),
            Some("Inception (2010) [4K SDR]")
        );

        // Moving target ignores itself in sibling list.
        let self_only = assess_target_collision(
            &[sibling],
            Some(VersionTargetId::new(100)),
            RootFolderId::new(10),
            "Inception (2010)",
            "4K HDR",
            None,
            VersionFolderLayout::SeparateFolders,
        );
        assert_eq!(self_only.level, CollisionLevel::None);
    }

    #[test]
    fn empty_conditions_rule_fails_closed_and_compiled_ruleset_matches_evaluator() {
        let empty_rule = base_rule(1, 10, "Orphaned Rule", 2, 20);
        assert!(empty_rule.conditions.is_empty());

        let direct = evaluate_routing_rules(std::slice::from_ref(&empty_rule), &base_ctx());
        assert_eq!(direct.matched_rule_id, None);
        assert_eq!(
            direct.trace[0].skipped_reason.as_deref(),
            Some("empty_conditions")
        );

        let compiled = CompiledRoutingRuleset::compile(vec![empty_rule]);
        let compiled_res = compiled.evaluate(&base_ctx());
        assert_eq!(compiled_res.matched_rule_id, None);
        assert_eq!(
            compiled_res.trace[0].skipped_reason.as_deref(),
            Some("empty_conditions")
        );
    }

    #[test]
    fn routing_handles_sdr_format_blank_file_attrs_interlaced_res_and_language_codes() {
        let mut sdr_fmt_rule = base_rule(1, 10, "SDR Format", 2, 20);
        sdr_fmt_rule.conditions.hdr_formats = vec!["SDR".into()];

        let mut lang_res_rule = base_rule(2, 20, "Anime 1080", 3, 30);
        lang_res_rule.conditions.original_languages = vec!["Japanese".into()];
        lang_res_rule.conditions.resolutions = vec!["1080p".into()];

        // Blank file_resolution/file_hdr_format must NOT count as file_present for SdrOnly/hdr_formats
        let blank_ctx = RoutingEvalContext {
            has_file: false,
            file_resolution: Some("   "),
            file_hdr_format: Some(""),
            ..base_ctx()
        };
        let blank_res = evaluate_routing_rules(std::slice::from_ref(&sdr_fmt_rule), &blank_ctx);
        assert_eq!(blank_res.matched_rule_id, None);

        // Actual SDR file (has_file=true, file_hdr_format=None) matches hdr_formats: ["SDR"]
        let sdr_ctx = RoutingEvalContext {
            has_file: true,
            file_resolution: Some("1080p"),
            file_hdr_format: None,
            ..base_ctx()
        };
        let sdr_res = evaluate_routing_rules(std::slice::from_ref(&sdr_fmt_rule), &sdr_ctx);
        assert_eq!(sdr_res.matched_rule_id, Some(RoutingRuleId::new(1)));

        // Interlaced 1080i + ISO language "ja" matches 1080p + "Japanese"
        let interlaced_ctx = RoutingEvalContext {
            has_file: true,
            file_resolution: Some("1080i"),
            original_language: Some("ja"),
            ..base_ctx()
        };
        let compiled = CompiledRoutingRuleset::compile(vec![lang_res_rule]);
        let lang_res = compiled.evaluate(&interlaced_ctx);
        assert_eq!(lang_res.matched_rule_id, Some(RoutingRuleId::new(2)));
    }

    #[test]
    fn collision_assessment_suggests_labels_for_default_shared_and_empty_with_edition() {
        let named_sibling = SiblingTargetInfo {
            version_target_id: VersionTargetId::new(100),
            root_folder_id: RootFolderId::new(10),
            folder_path: "Inception (2010)".to_string(),
            label: "4K".to_string(),
            edition: None,
        };
        // SharedFolder: Default in same folder as named sibling is a hard collision and MUST suggest a label
        let res_default = assess_target_collision(
            std::slice::from_ref(&named_sibling),
            None,
            RootFolderId::new(10),
            "Inception (2010)",
            "Default",
            None,
            VersionFolderLayout::SharedFolder,
        );
        assert_eq!(res_default.level, CollisionLevel::PathOrLabelCollision);
        assert_eq!(res_default.suggested_label.as_deref(), Some("Default (2)"));

        // SharedFolder: empty label + edition colliding with Default sibling suggests the edition label
        let default_sibling = SiblingTargetInfo {
            version_target_id: VersionTargetId::new(101),
            root_folder_id: RootFolderId::new(10),
            folder_path: "Inception (2010)".to_string(),
            label: "Default".to_string(),
            edition: None,
        };
        let res_empty_ed = assess_target_collision(
            std::slice::from_ref(&default_sibling),
            None,
            RootFolderId::new(10),
            "Inception (2010)",
            "",
            Some("IMAX"),
            VersionFolderLayout::SharedFolder,
        );
        assert_eq!(res_empty_ed.level, CollisionLevel::PathOrLabelCollision);
        assert_eq!(res_empty_ed.suggested_label.as_deref(), Some("IMAX"));
    }
}
