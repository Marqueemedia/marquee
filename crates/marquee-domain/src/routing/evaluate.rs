//! Pure routing rule compilation, condition matching, and deterministic evaluation.
//!
//! Owns `compile_edition_regex`, `normalize_resolution_token`, `profile_strict_resolutions`,
//! `CompiledRoutingRuleset`, and `evaluate_routing_rules`. Does *not* own collision disambiguation
//! (`super::collision`) or persistence (`marquee-core::routing`).
//! Invariants: control chars are rejected in `edition_regex`; length/DFA limits prevent ReDoS.

use regex::{Regex, RegexBuilder};

use super::{RoutingEvalContext, RoutingEvaluationResult, RoutingRuleSpec, RuleEvaluationTrace};
use crate::enums::HdrMatchMode;
use crate::quality::QualityProfile;

/// Maximum character length allowed for user-supplied `edition_regex` patterns.
pub const EDITION_REGEX_MAX_LEN: usize = 256;

/// Compiled NFA/DFA size limit for `edition_regex` to guard against regex DoS.
pub const EDITION_REGEX_SIZE_LIMIT: usize = 64 * 1024;

/// Compile a routing rule's `edition_regex` with bounded length, control-char, and memory limits.
pub fn compile_edition_regex(pattern: &str) -> Result<Regex, String> {
    if pattern.chars().any(char::is_control) {
        return Err("edition_regex must not contain control characters".to_string());
    }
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
/// Inspects every allowed `QualityTierConfig` in `profile.qualities`. `Telesync` and `CAM` map
/// to `"SD"`. Returns an empty `Vec` if no tiers are allowed or if any allowed tier has an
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

    // Match canonical HDR format families against composite strings such as "DV HDR10+".
    match expected.as_str() {
        "dv" | "dolby vision" | "dovi" => {
            actual.contains("dv") || actual.contains("dolby vision") || actual.contains("dovi")
        }
        "hdr10+" | "hdr10plus" => actual.contains("hdr10+") || actual.contains("hdr10plus"),
        "hdr10" => actual.contains("hdr10"),
        "hlg" => actual.contains("hlg"),
        "hdr" => is_file_hdr(Some(&actual)),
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
    // When `expected` carries an explicit regional subtag (e.g. `pt-PT`, `es-ES`), never strip
    // it to a base language; require an exact normalized regional match instead.
    if expected_trimmed.contains(['-', '_']) {
        let actual_norm = actual_trimmed.replace('_', "-");
        let expected_norm = expected_trimmed.replace('_', "-");
        return actual_norm.eq_ignore_ascii_case(&expected_norm);
    }
    if match (
        crate::quality::normalize_language_code_or_name(actual_trimmed),
        crate::quality::normalize_language_code_or_name(expected_trimmed),
    ) {
        (Some(a), Some(e)) => {
            a.eq_ignore_ascii_case(e)
                || (e.eq_ignore_ascii_case("Portuguese")
                    && a.eq_ignore_ascii_case("Portuguese (Brazil)"))
                || (e.eq_ignore_ascii_case("Spanish")
                    && a.eq_ignore_ascii_case("Spanish (Latino)"))
        }
        (Some(a), None) => a.eq_ignore_ascii_case(expected_trimmed),
        (None, Some(e)) => actual_trimmed.eq_ignore_ascii_case(e),
        (None, None) => false,
    } {
        return true;
    }
    // Base ISO-639 subtag rule (e.g. "pt", "es", "nl") matches regional variants ("pt-BR",
    // "es-MX", "nl-BE"), while explicit regional rules stay strict (handled above).
    if let Some((actual_base, _)) = actual_trimmed.split_once(['-', '_']) {
        if actual_base.eq_ignore_ascii_case(expected_trimmed) {
            return true;
        }
        if let (Some(a), Some(e)) = (
            crate::quality::normalize_language_code_or_name(actual_base),
            crate::quality::normalize_language_code_or_name(expected_trimmed),
        ) {
            return a.eq_ignore_ascii_case(e);
        }
    }
    false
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
        let mut winner: Option<&RoutingRuleSpec> = None;
        let mut trace = Vec::with_capacity(self.rules.len());
        let prep = PreparedEvalContext::from_ctx(ctx);

        for entry in &self.rules {
            let entry_trace = evaluate_single_rule(
                &entry.spec,
                ctx,
                &prep,
                Some(&entry.allowed_resolutions),
                Some(entry.edition_regex.as_ref()),
            );
            if entry_trace.matched && winner.is_none() {
                winner = Some(&entry.spec);
            }
            trace.push(entry_trace);
        }

        build_evaluation_result(winner, trace)
    }
}

struct PreparedEvalContext<'a> {
    file_resolution: Option<&'a str>,
    file_hdr_format: Option<&'a str>,
    file_present: bool,
}

impl<'a> PreparedEvalContext<'a> {
    fn from_ctx(ctx: &RoutingEvalContext<'a>) -> Self {
        let file_resolution = ctx.file_resolution.map(str::trim).filter(|s| !s.is_empty());
        let file_hdr_format = ctx.file_hdr_format.map(str::trim).filter(|s| !s.is_empty());
        let file_present = ctx.has_file || file_resolution.is_some() || file_hdr_format.is_some();
        Self {
            file_resolution,
            file_hdr_format,
            file_present,
        }
    }
}

fn evaluate_single_rule(
    rule: &RoutingRuleSpec,
    ctx: &RoutingEvalContext<'_>,
    prep: &PreparedEvalContext<'_>,
    precomputed_resolutions: Option<&[&'static str]>,
    precomputed_regex: Option<Option<&Result<Regex, ()>>>,
) -> RuleEvaluationTrace {
    if !rule.enabled {
        return RuleEvaluationTrace {
            rule_id: rule.id,
            rule_name: rule.name.clone(),
            priority: rule.priority,
            enabled: false,
            matched: false,
            skipped_reason: Some("disabled".to_string()),
            failed_conditions: Vec::new(),
        };
    }

    if rule.media_type != ctx.media_type {
        return RuleEvaluationTrace {
            rule_id: rule.id,
            rule_name: rule.name.clone(),
            priority: rule.priority,
            enabled: true,
            matched: false,
            skipped_reason: Some("media_type_mismatch".to_string()),
            failed_conditions: Vec::new(),
        };
    }

    // Fail closed if a rule has no configured conditions (e.g., after CASCADE delete).
    if rule.conditions.is_empty() {
        return RuleEvaluationTrace {
            rule_id: rule.id,
            rule_name: rule.name.clone(),
            priority: rule.priority,
            enabled: true,
            matched: false,
            skipped_reason: Some("empty_conditions".to_string()),
            failed_conditions: Vec::new(),
        };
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
        let owned_res;
        let allowed_res: &[&'static str] = match precomputed_resolutions {
            Some(slice) => slice,
            None => {
                owned_res = cond
                    .resolutions
                    .iter()
                    .filter_map(|r| normalize_resolution_token(r))
                    .collect::<Vec<_>>();
                &owned_res
            }
        };

        let ok = if allowed_res.is_empty() {
            false
        } else if let Some(file_res) = prep.file_resolution {
            normalize_resolution_token(file_res).is_some_and(|norm| allowed_res.contains(&norm))
        } else if !ctx.profile_strict_resolutions.is_empty() {
            ctx.profile_strict_resolutions.iter().all(|prof_res| {
                normalize_resolution_token(prof_res).is_some_and(|norm| allowed_res.contains(&norm))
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
            if !prep.file_present || !is_file_hdr(prep.file_hdr_format) {
                failed.push("hdr_mode".to_string());
            }
        }
        HdrMatchMode::SdrOnly => {
            if !prep.file_present || is_file_hdr(prep.file_hdr_format) {
                failed.push("hdr_mode".to_string());
            }
        }
    }

    // 6. Specific HDR formats (OR within list; supports "SDR" when file has no HDR metadata)
    if !cond.hdr_formats.is_empty() {
        let ok = if !prep.file_present {
            false
        } else if let Some(actual) = prep.file_hdr_format {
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

    // 9. Edition regex (pre-compiled if available; short-circuits when edition is absent/blank)
    let regex_failed = match precomputed_regex {
        Some(Some(compiled_re)) => match ctx.edition.map(str::trim).filter(|ed| !ed.is_empty()) {
            Some(ed) => !matches!(compiled_re, Ok(re) if re.is_match(ed)),
            None => true,
        },
        Some(None) => false,
        None => match cond
            .edition_regex
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            Some(pattern) => match ctx.edition.map(str::trim).filter(|ed| !ed.is_empty()) {
                Some(ed) => !compile_edition_regex(pattern).is_ok_and(|re| re.is_match(ed)),
                None => true,
            },
            None => false,
        },
    };
    if regex_failed {
        failed.push("edition_regex".to_string());
    }

    RuleEvaluationTrace {
        rule_id: rule.id,
        rule_name: rule.name.clone(),
        priority: rule.priority,
        enabled: true,
        matched: failed.is_empty(),
        skipped_reason: None,
        failed_conditions: failed,
    }
}

fn build_evaluation_result(
    winner: Option<&RoutingRuleSpec>,
    trace: Vec<RuleEvaluationTrace>,
) -> RoutingEvaluationResult {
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
/// The first matching enabled rule for `ctx.media_type` wins; all rules are included in `trace`.
pub fn evaluate_routing_rules(
    rules: &[RoutingRuleSpec],
    ctx: &RoutingEvalContext<'_>,
) -> RoutingEvaluationResult {
    let mut ordered: Vec<&RoutingRuleSpec> = rules.iter().collect();
    ordered.sort_by_key(|r| (r.priority, r.id));

    let mut winner: Option<&RoutingRuleSpec> = None;
    let mut trace = Vec::with_capacity(ordered.len());
    let prep = PreparedEvalContext::from_ctx(ctx);

    for rule in ordered {
        let entry_trace = evaluate_single_rule(rule, ctx, &prep, None, None);
        if entry_trace.matched && winner.is_none() {
            winner = Some(rule);
        }
        trace.push(entry_trace);
    }

    build_evaluation_result(winner, trace)
}
