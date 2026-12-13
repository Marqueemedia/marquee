use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::parser::{ParsedRelease, parse_release_name};

use super::compiled::{CompiledCondition, CompiledCustomFormat, CompiledRuleset, ConditionKind};
use super::{
    QualityProfile, SeaDexMatch, effective_quality_rank, effective_tier_rank,
    resolve_quality_name,
};

/// Optional contextual metadata passed into release scoring so `SizeSpecification`,
/// `IndexerFlagSpecification`, and `LanguageSpecification` (`Original`) evaluate accurately.
#[derive(Debug, Clone, Default)]
pub struct ScoreContext<'a> {
    pub size_bytes: Option<u64>,
    pub runtime_mins: Option<i32>,
    pub indexer_flags: &'a [String],
    pub original_language: Option<&'a str>,
    pub community_bad_groups: &'a [String],
    pub seadex_match: Option<&'a SeaDexMatch>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct MatchedFormat {
    pub id: String,
    pub name: String,
    pub score: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct ReleaseEvaluation {
    pub raw_title: String,
    pub parsed: ParsedRelease,
    pub quality: String,
    /// Lower index in profile.qualities = higher rank (0 is highest).
    pub quality_rank: Option<usize>,
    pub quality_allowed: bool,
    pub matched_formats: Vec<MatchedFormat>,
    pub custom_format_score: i32,
    pub accepted: bool,
    pub rejection_reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct UpgradeDecision {
    pub should_upgrade: bool,
    pub reason: String,
}

/// Evaluate a release name (plus optional size & runtime) against a QualityProfile and CompiledRuleset.
pub fn score_release(
    raw_title: &str,
    size_bytes: Option<u64>,
    runtime_mins: Option<i32>,
    profile: &QualityProfile,
    ruleset: &CompiledRuleset,
) -> ReleaseEvaluation {
    score_release_with_bad_groups(raw_title, size_bytes, runtime_mins, profile, ruleset, &[])
}

/// Evaluate a release name with an explicit list of community bad release groups (for Simple Lifecycle Mode).
pub fn score_release_with_bad_groups(
    raw_title: &str,
    size_bytes: Option<u64>,
    runtime_mins: Option<i32>,
    profile: &QualityProfile,
    ruleset: &CompiledRuleset,
    community_bad_groups: &[String],
) -> ReleaseEvaluation {
    let ctx = ScoreContext {
        size_bytes,
        runtime_mins,
        indexer_flags: &[],
        original_language: None,
        community_bad_groups,
        seadex_match: None,
    };
    score_release_with_context(raw_title, profile, ruleset, &ctx)
}

/// Evaluate a release name against a QualityProfile and CompiledRuleset using full `ScoreContext`.
pub fn score_release_with_context(
    raw_title: &str,
    profile: &QualityProfile,
    ruleset: &CompiledRuleset,
    ctx: &ScoreContext<'_>,
) -> ReleaseEvaluation {
    let parsed = parse_release_name(raw_title);
    let quality = resolve_quality_name(&parsed);

    let mut rejection_reasons = Vec::new();

    // 1. Check quality tier allow-list and effective (group-aware) rank
    let tier_pos = profile
        .qualities
        .iter()
        .position(|t| t.name.eq_ignore_ascii_case(&quality));

    let (quality_allowed, quality_rank) = match tier_pos {
        Some(idx) => {
            let tier = &profile.qualities[idx];
            if !tier.allowed {
                rejection_reasons.push(format!(
                    "Quality '{quality}' is not allowed in profile '{}'",
                    profile.name
                ));
            }
            // Optional MB/min size limit check
            if let (Some(bytes), Some(mins)) = (ctx.size_bytes, ctx.runtime_mins)
                && mins > 0
            {
                let mb_per_min = (bytes as f64 / (1024.0 * 1024.0)) / (mins as f64);
                if let Some(min_mb) = tier.min_mb_per_min
                    && mb_per_min < min_mb
                {
                    rejection_reasons.push(format!(
                        "Size {mb_per_min:.1} MB/min is below minimum {min_mb:.1} MB/min for {quality}"
                    ));
                }
                if let Some(max_mb) = tier.max_mb_per_min
                    && max_mb > 0.0
                    && mb_per_min > max_mb
                {
                    rejection_reasons.push(format!(
                        "Size {mb_per_min:.1} MB/min exceeds maximum {max_mb:.1} MB/min for {quality}"
                    ));
                }
            }
            (tier.allowed, Some(effective_tier_rank(&profile.qualities, idx)))
        }
        None => {
            rejection_reasons.push(format!(
                "Quality '{quality}' is not defined in profile '{}'",
                profile.name
            ));
            (false, None)
        }
    };

    // 2. Evaluate either Simple Lifecycle Mode rules OR compiled Custom Formats
    let mut matched_formats = Vec::new();
    let mut custom_format_score = 0;

    if let Some(simple_cfg) = profile.simple_config.as_ref().filter(|c| c.enabled) {
        let (s_score, s_matched, s_rejections) = super::simple::evaluate_simple_rules(
            raw_title,
            &parsed,
            simple_cfg,
            ctx.community_bad_groups,
            ctx.original_language,
            ctx.seadex_match,
        );
        custom_format_score = s_score;
        matched_formats = s_matched;
        rejection_reasons.extend(s_rejections);
    } else {
        for compiled_cf in &ruleset.custom_formats {
            if matches_custom_format_with_context(raw_title, &parsed, compiled_cf, ctx) {
                let cf = &compiled_cf.format;
                let score = profile.format_scores.get(&cf.id).copied().unwrap_or(0);
                custom_format_score = custom_format_score.saturating_add(score);
                matched_formats.push(MatchedFormat {
                    id: cf.id.to_string(),
                    name: cf.name.clone(),
                    score,
                });
            }
        }

        if custom_format_score < profile.min_format_score {
            rejection_reasons.push(format!(
                "Custom format score ({custom_format_score}) is below minimum ({})",
                profile.min_format_score
            ));
        }
    }

    let accepted = rejection_reasons.is_empty();

    ReleaseEvaluation {
        raw_title: raw_title.to_string(),
        parsed,
        quality,
        quality_rank,
        quality_allowed,
        matched_formats,
        custom_format_score,
        accepted,
        rejection_reasons,
    }
}

/// Decide whether `candidate` should upgrade `current` under `profile`.
pub fn is_upgrade(
    current: &ReleaseEvaluation,
    candidate: &ReleaseEvaluation,
    profile: &QualityProfile,
) -> UpgradeDecision {
    if !candidate.accepted {
        return UpgradeDecision {
            should_upgrade: false,
            reason: format!(
                "Candidate rejected: {}",
                candidate.rejection_reasons.join("; ")
            ),
        };
    }

    if !profile.upgrade_allowed {
        return UpgradeDecision {
            should_upgrade: false,
            reason: "Upgrades are disabled for this quality profile".to_string(),
        };
    }

    let cutoff_rank = effective_quality_rank(&profile.qualities, &profile.cutoff_quality);

    let cur_rank = current.quality_rank.unwrap_or(usize::MAX);
    let cand_rank = candidate.quality_rank.unwrap_or(usize::MAX);

    // Lower rank index = higher quality.
    let current_meets_quality_cutoff = cutoff_rank.is_some_and(|c| cur_rank <= c);

    // 1. Candidate has strictly higher quality tier
    if cand_rank < cur_rank {
        if current_meets_quality_cutoff {
            return UpgradeDecision {
                should_upgrade: false,
                reason: format!(
                    "Current quality '{}' already meets cutoff '{}'",
                    current.quality, profile.cutoff_quality
                ),
            };
        }
        return UpgradeDecision {
            should_upgrade: true,
            reason: format!(
                "Higher quality tier: '{}' -> '{}'",
                current.quality, candidate.quality
            ),
        };
    }

    // 2. Same quality tier (or same Quality Group) -> compare Revisions and Custom Format scores
    if cand_rank == cur_rank {
        // Revision upgrade (PROPER / REPACK / REAL / v2) when CF score is equal or better
        if candidate.parsed.revision > current.parsed.revision
            && candidate.custom_format_score >= current.custom_format_score
        {
            let label = candidate.parsed.revision.label().unwrap_or("PROPER");
            return UpgradeDecision {
                should_upgrade: true,
                reason: format!("Revision upgrade ({label})"),
            };
        }

        let effective_cf_cutoff = profile.effective_cutoff_format_score();
        if current.custom_format_score >= effective_cf_cutoff {
            return UpgradeDecision {
                should_upgrade: false,
                reason: format!(
                    "Current CF score ({}) already meets cutoff ({effective_cf_cutoff})",
                    current.custom_format_score
                ),
            };
        }

        let min_inc = profile.min_upgrade_increment.max(1);
        let delta = candidate
            .custom_format_score
            .saturating_sub(current.custom_format_score);
        if delta >= min_inc {
            return UpgradeDecision {
                should_upgrade: true,
                reason: format!(
                    "Higher CF score (+{delta}): {} -> {}",
                    current.custom_format_score, candidate.custom_format_score
                ),
            };
        }
        return UpgradeDecision {
            should_upgrade: false,
            reason: format!(
                "CF score delta ({delta}) is below minimum upgrade increment ({min_inc})"
            ),
        };
    }

    UpgradeDecision {
        should_upgrade: false,
        reason: format!(
            "Candidate quality '{}' is lower than current '{}'",
            candidate.quality, current.quality
        ),
    }
}

/// Evaluate all conditions of a pre-compiled Custom Format using exact Radarr/Sonarr v3 semantics:
/// - All `required == true` conditions MUST pass.
/// - `required == false` (optional) conditions are grouped by specification type
///   (`condition_type`): within each type group, at least ONE condition must pass
///   (OR within a type, AND across different types).
pub fn matches_custom_format(
    raw_title: &str,
    parsed: &ParsedRelease,
    cf: &CompiledCustomFormat,
) -> bool {
    matches_custom_format_with_context(raw_title, parsed, cf, &ScoreContext::default())
}

pub fn matches_custom_format_with_context(
    raw_title: &str,
    parsed: &ParsedRelease,
    cf: &CompiledCustomFormat,
    ctx: &ScoreContext<'_>,
) -> bool {
    if cf.conditions.is_empty() {
        return false;
    }

    for cond in &cf.conditions {
        if cond.condition.required && !evaluate_condition(raw_title, parsed, cond, ctx) {
            return false;
        }
    }

    let mut builtin_groups: [Option<bool>; 12] = [None; 12];
    let mut other_groups: Vec<(&str, bool)> = Vec::new();

    for cond in &cf.conditions {
        if cond.condition.required {
            continue;
        }
        let passed = evaluate_condition(raw_title, parsed, cond, ctx);
        if let Some(idx) = cond.kind.group_index() {
            let slot = &mut builtin_groups[idx];
            *slot = Some(slot.unwrap_or(false) || passed);
        } else {
            let key = cond.kind.group_key();
            if let Some((_, val)) = other_groups.iter_mut().find(|(k, _)| *k == key) {
                *val |= passed;
            } else {
                other_groups.push((key, passed));
            }
        }
    }

    builtin_groups.into_iter().flatten().all(|passed| passed)
        && other_groups.into_iter().all(|(_, passed)| passed)
}

/// Normalize ISO 639-1 / ISO 639-2 language codes or names to canonical language names
/// used by `parser.rs` (e.g. `"ja"` -> `"Japanese"`, `"en"` -> `"English"`).
pub fn normalize_language_code_or_name(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "en" | "eng" | "english" => Some("English"),
        "ja" | "jpn" | "japanese" => Some("Japanese"),
        "ko" | "kor" | "korean" => Some("Korean"),
        "fr" | "fre" | "fra" | "french" => Some("French"),
        "es" | "spa" | "spanish" => Some("Spanish"),
        "de" | "ger" | "deu" | "german" => Some("German"),
        "it" | "ita" | "italian" => Some("Italian"),
        "zh" | "zho" | "chi" | "chinese" | "mandarin" | "cantonese" => Some("Chinese"),
        "pt" | "por" | "portuguese" => Some("Portuguese"),
        "ru" | "rus" | "russian" => Some("Russian"),
        "hi" | "hin" | "hindi" => Some("Hindi"),
        "nl" | "nld" | "dut" | "dutch" => Some("Dutch"),
        "sv" | "swe" | "swedish" => Some("Swedish"),
        "no" | "nor" | "nb" | "nn" | "norwegian" => Some("Norwegian"),
        "da" | "dan" | "danish" => Some("Danish"),
        "fi" | "fin" | "finnish" => Some("Finnish"),
        "pl" | "pol" | "polish" => Some("Polish"),
        "tr" | "tur" | "turkish" => Some("Turkish"),
        "ar" | "ara" | "arabic" => Some("Arabic"),
        "th" | "tha" | "thai" => Some("Thai"),
        "vi" | "vie" | "vietnamese" => Some("Vietnamese"),
        "cs" | "ces" | "cze" | "czech" => Some("Czech"),
        "hu" | "hun" | "hungarian" => Some("Hungarian"),
        "el" | "ell" | "gre" | "greek" => Some("Greek"),
        "he" | "heb" | "hebrew" => Some("Hebrew"),
        "uk" | "ukr" | "ukrainian" => Some("Ukrainian"),
        _ => None,
    }
}

fn parse_finite_f64(raw: &str) -> Option<f64> {
    let val = raw.trim().parse::<f64>().ok()?;
    val.is_finite().then_some(val)
}

fn evaluate_size_condition(pattern: &str, size_bytes: Option<u64>) -> bool {
    let Some(bytes) = size_bytes else {
        return false;
    };
    let gb = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Some((min_s, max_s)) = trimmed.split_once("..") {
        let min_clean = min_s.trim();
        let max_clean = max_s.trim();
        if min_clean.is_empty() && max_clean.is_empty() {
            return false;
        }
        let min_gb = if min_clean.is_empty() {
            0.0
        } else {
            let Some(v) = parse_finite_f64(min_clean) else {
                return false;
            };
            v
        };
        let max_gb = if max_clean.is_empty() {
            f64::INFINITY
        } else {
            let Some(v) = parse_finite_f64(max_clean) else {
                return false;
            };
            if v < 0.0 {
                return false;
            }
            v
        };
        return gb >= min_gb && gb <= max_gb;
    }
    if let Some(rest) = trimmed.strip_prefix(">=")
        && let Some(min_gb) = parse_finite_f64(rest)
    {
        return gb >= min_gb;
    }
    if let Some(rest) = trimmed.strip_prefix("<=")
        && let Some(max_gb) = parse_finite_f64(rest)
    {
        return gb <= max_gb;
    }
    if let Some(rest) = trimmed.strip_prefix('>')
        && let Some(min_gb) = parse_finite_f64(rest)
    {
        return gb > min_gb;
    }
    if let Some(rest) = trimmed.strip_prefix('<')
        && let Some(max_gb) = parse_finite_f64(rest)
    {
        return gb < max_gb;
    }
    if let Some(min_gb) = parse_finite_f64(trimmed) {
        return gb >= min_gb;
    }
    false
}

fn canonicalize_flag_token(raw: &str) -> String {
    let clean = raw.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    match clean.as_str() {
        "1" | "freeleech" | "g_freeleech" => "freeleech".to_string(),
        "2" | "halfleech" | "g_halfleech" => "halfleech".to_string(),
        "4" | "doubleupload" | "double_upload" | "g_doubleupload" => "doubleupload".to_string(),
        "8" | "ptp_golden" => "ptp_golden".to_string(),
        "16" | "ptp_approved" => "ptp_approved".to_string(),
        "32" | "internal" | "g_internal" => "internal".to_string(),
        "64" | "scene" | "g_scene" => "scene".to_string(),
        "128" | "freeleech75" | "g_freeleech75" => "freeleech75".to_string(),
        "256" | "freeleech25" | "g_freeleech25" => "freeleech25".to_string(),
        "512" | "nuked" | "g_nuked" => "nuked".to_string(),
        other => other.strip_prefix("g_").unwrap_or(other).to_string(),
    }
}

fn evaluate_indexer_flag_condition(pattern: &str, indexer_flags: &[String]) -> bool {
    if indexer_flags.is_empty() {
        return false;
    }
    let expected = canonicalize_flag_token(pattern);
    if expected.is_empty() {
        return false;
    }
    indexer_flags
        .iter()
        .any(|flag| canonicalize_flag_token(flag) == expected)
}

fn evaluate_condition(
    raw_title: &str,
    parsed: &ParsedRelease,
    cond: &CompiledCondition,
    ctx: &ScoreContext<'_>,
) -> bool {
    match &cond.kind {
        ConditionKind::Size => {
            let matched = evaluate_size_condition(&cond.condition.pattern, ctx.size_bytes);
            if cond.condition.negate { !matched } else { matched }
        }
        ConditionKind::IndexerFlag => {
            let matched =
                evaluate_indexer_flag_condition(&cond.condition.pattern, ctx.indexer_flags);
            if cond.condition.negate { !matched } else { matched }
        }
        ConditionKind::Language => {
            let pat_low = cond.condition.pattern.trim().to_ascii_lowercase();
            let matched = if pat_low == "any" || pat_low == "-1" {
                true
            } else if pat_low == "original" || pat_low == "-2" {
                let expected_lang = ctx
                    .original_language
                    .and_then(normalize_language_code_or_name)
                    .unwrap_or("English");
                parsed.dual_audio
                    || parsed.languages.iter().any(|l| {
                        l.eq_ignore_ascii_case(expected_lang)
                            || l.eq_ignore_ascii_case("multi")
                            || l.eq_ignore_ascii_case("dual")
                            || l.eq_ignore_ascii_case("dual-audio")
                            || l.eq_ignore_ascii_case("dual audio")
                    })
            } else if !cond.compiled_pattern.is_valid() {
                return false;
            } else if parsed.languages.is_empty() {
                false
            } else {
                let joined = parsed.languages.join(" ");
                let Some(hit) = cond.compiled_pattern.is_match_checked(&joined) else {
                    return false;
                };
                hit
            };
            if cond.condition.negate { !matched } else { matched }
        }
        ConditionKind::Other(_) => false,
        kind => {
            if !cond.compiled_pattern.is_valid() {
                return false;
            }
            let is_source = kind.is_source_like();
            let target = match kind {
                ConditionKind::ReleaseTitle => Some(raw_title),
                ConditionKind::ReleaseGroup => parsed.release_group.as_deref(),
                ConditionKind::Resolution => parsed.resolution.as_deref(),
                ConditionKind::Source => parsed.quality_source.as_deref(),
                ConditionKind::QualityModifier => parsed.quality_modifier.as_deref(),
                ConditionKind::Hdr => parsed.hdr_format.as_deref(),
                ConditionKind::AudioCodec => parsed.audio_codec.as_deref(),
                ConditionKind::VideoCodec => parsed.video_codec.as_deref(),
                ConditionKind::Edition => parsed.edition.as_deref(),
                ConditionKind::Language
                | ConditionKind::Size
                | ConditionKind::IndexerFlag
                | ConditionKind::Other(_) => {
                    unreachable!()
                }
            };

            let matched = match target {
                Some(text) => {
                    let Some(direct) = cond.compiled_pattern.is_match_checked(text) else {
                        return false;
                    };
                    if !direct && is_source && text.contains('-') {
                        // Allow patterns like "WEBDL" (from TRaSH guides) to match normalized "WEB-DL".
                        let Some(alt) = cond
                            .compiled_pattern
                            .is_match_checked(&text.replace('-', ""))
                        else {
                            return false;
                        };
                        alt
                    } else {
                        direct
                    }
                }
                None => false,
            };

            if cond.condition.negate { !matched } else { matched }
        }
    }
}

/// Lightweight file descriptor used to match a scanned target's files to the best Simple profile.
#[derive(Debug, Clone)]
pub struct ProfileMatchFile<'a> {
    pub release_name: &'a str,
    /// Optional probed/stored canonical quality tier (takes precedence over filename-parsed tier).
    pub quality_tier: Option<&'a str>,
    pub size_bytes: Option<u64>,
    pub runtime_mins: Option<i32>,
    pub original_language: Option<&'a str>,
}

/// Select the best-matching **Simple** quality profile for a scanned target's files.
///
/// Only profiles matching `media_type` with `simple_config.is_some()` are considered.
/// Candidates must accept at least one file (allowed quality tier and score >= `min_format_score`),
/// and are ranked by:
/// 1. Most accepted files
/// 2. Most files meeting the profile's cutoff
/// 3. Most files sitting directly at the profile's cutoff tier/group
/// 4. Smallest total rank distance from cutoff across accepted files
/// 5. Highest total format / Simple rule score across accepted files
/// 6. Fewest allowed quality tiers (more specific profile preferred over catch-all)
/// 7. Library default preference (`preferred_default_id`)
/// 8. Lowest profile ID (deterministic tie-breaker)
///
/// Returns `preferred_default_id` if no files are provided or no Simple profile accepts any file.
pub fn select_best_matching_simple_profile(
    media_type: &str,
    files: &[ProfileMatchFile<'_>],
    profiles: &[QualityProfile],
    ruleset: &CompiledRuleset,
    bad_groups: &[String],
    preferred_default_id: Option<crate::QualityProfileId>,
) -> Option<crate::QualityProfileId> {
    use std::cmp::Reverse;

    if files.is_empty() {
        return preferred_default_id;
    }

    let resolved_tiers: Vec<String> = files
        .iter()
        .map(|f| {
            f.quality_tier
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| resolve_quality_name(&parse_release_name(f.release_name)))
        })
        .collect();

    type ProfileMatchRank = (
        usize,
        usize,
        usize,
        Reverse<usize>,
        i64,
        Reverse<usize>,
        bool,
        Reverse<i64>,
    );
    let mut best: Option<(ProfileMatchRank, crate::QualityProfileId)> = None;

    for profile in profiles {
        if !profile.media_type.eq_ignore_ascii_case(media_type) || profile.simple_config.is_none() {
            continue;
        }

        let cutoff_rank = effective_quality_rank(&profile.qualities, &profile.cutoff_quality);
        let cutoff_cf = profile.effective_cutoff_format_score();

        let mut accepted_count: usize = 0;
        let mut cutoff_met_count: usize = 0;
        let mut exact_cutoff_count: usize = 0;
        let mut total_cutoff_distance: usize = 0;
        let mut total_cf_score: i64 = 0;

        for (file, tier) in files.iter().zip(resolved_tiers.iter()) {
            let is_allowed = profile
                .qualities
                .iter()
                .find(|q| q.name.eq_ignore_ascii_case(tier))
                .is_some_and(|q| q.allowed);
            if !is_allowed {
                continue;
            }
            let Some(file_rank) = effective_quality_rank(&profile.qualities, tier) else {
                continue;
            };

            let ctx = ScoreContext {
                size_bytes: file.size_bytes,
                runtime_mins: file.runtime_mins,
                community_bad_groups: bad_groups,
                original_language: file.original_language,
                ..Default::default()
            };
            let eval = score_release_with_context(file.release_name, profile, ruleset, &ctx);
            if eval.custom_format_score < profile.min_format_score {
                continue;
            }

            accepted_count += 1;
            total_cf_score += i64::from(eval.custom_format_score);

            let meets_cutoff = if !profile.upgrade_allowed {
                true
            } else if let Some(cr) = cutoff_rank {
                file_rank <= cr && eval.custom_format_score >= cutoff_cf
            } else {
                false
            };
            if meets_cutoff {
                cutoff_met_count += 1;
            }

            if let Some(cr) = cutoff_rank {
                if file_rank == cr {
                    exact_cutoff_count += 1;
                }
                total_cutoff_distance = total_cutoff_distance
                    .saturating_add((file_rank as isize - cr as isize).unsigned_abs());
            } else {
                total_cutoff_distance = total_cutoff_distance.saturating_add(usize::from(u16::MAX));
            }
        }

        if accepted_count == 0 {
            continue;
        }

        let allowed_tier_count = profile.qualities.iter().filter(|q| q.allowed).count();
        let is_preferred = preferred_default_id == Some(profile.id);
        let key = (
            accepted_count,
            cutoff_met_count,
            exact_cutoff_count,
            Reverse(total_cutoff_distance),
            total_cf_score,
            Reverse(allowed_tier_count),
            is_preferred,
            Reverse(profile.id.as_i64()),
        );

        if best.as_ref().is_none_or(|(best_key, _)| key > *best_key) {
            best = Some((key, profile.id));
        }
    }

    best.map(|(_, id)| id).or(preferred_default_id)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::{CustomFormatId, QualityProfileId};

    use super::*;
    use crate::quality::simple::SimpleProfileConfig;
    use crate::quality::{CustomFormat, FormatCondition, default_all_tiers};

    #[test]
    fn optional_conditions_are_ored_within_type_and_anded_across_types() {
        // Profilarr Tier 1 style: optional Resolution (1080p) + optional ReleaseGroup (DON | FraMeSToR).
        // A 1080p release from SPARKS must NOT match just because Resolution=1080p passed.
        let cf = CompiledCustomFormat::compile(CustomFormat {
            id: CustomFormatId::new(1),
            name: "1080p Quality Tier 1".to_string(),
            description: None,
            category: "release_groups".to_string(),
            include_when_renaming: false,
            conditions: vec![
                FormatCondition {
                    name: "1080p".to_string(),
                    condition_type: "resolution".to_string(),
                    pattern: "1080p".to_string(),
                    negate: false,
                    required: false,
                },
                FormatCondition {
                    name: "DON".to_string(),
                    condition_type: "release_group".to_string(),
                    pattern: "^DON$".to_string(),
                    negate: false,
                    required: false,
                },
                FormatCondition {
                    name: "FraMeSToR".to_string(),
                    condition_type: "release_group".to_string(),
                    pattern: "^FraMeSToR$".to_string(),
                    negate: false,
                    required: false,
                },
            ],
            source: "profilarr".to_string(),
            external_id: None,
        });

        let sparks = parse_release_name("Dune.Part.Two.2024.1080p.BluRay.x264-SPARKS");
        assert!(!matches_custom_format(
            "Dune.Part.Two.2024.1080p.BluRay.x264-SPARKS",
            &sparks,
            &cf
        ));

        let don = parse_release_name("Dune.Part.Two.2024.1080p.BluRay.x264-DON");
        assert!(matches_custom_format(
            "Dune.Part.Two.2024.1080p.BluRay.x264-DON",
            &don,
            &cf
        ));
    }

    #[test]
    fn simple_lifecycle_mode_cam_codec_and_bad_groups() {
        let mut qualities = default_all_tiers(false);
        for q in &mut qualities {
            if matches!(q.name.as_str(), "CAM" | "WEBDL-1080p" | "Bluray-1080p") {
                q.allowed = true;
            }
        }
        let cfg = SimpleProfileConfig {
            enabled: true,
            codec: "h264_only".to_string(),
            avoid_groups: vec!["1XBET".to_string()],
            prefer_groups: vec!["YTS".to_string()],
            ..Default::default()
        };

        let profile = QualityProfile {
            id: QualityProfileId::new(1),
            name: "Watch ASAP".to_string(),
            media_type: "movie".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities,
            format_scores: BTreeMap::new(),
            source: "custom".to_string(),
            external_id: None,
            simple_config: Some(cfg),
        };
        let ruleset = CompiledRuleset::default();
        let bad_groups = vec!["YTS".to_string(), "MeGusta".to_string(), "EVO".to_string()];

        // 1. CAM / Workprint tier is allowed even from community LQ groups (EVO),
        //    while explicit user avoid_groups (1XBET) still blocks it.
        let cam = score_release_with_bad_groups(
            "Dune.Part.Two.2024.WORKPRINT.x264-EVO",
            None,
            None,
            &profile,
            &ruleset,
            &bad_groups,
        );
        assert_eq!(cam.quality, "CAM");
        assert!(cam.accepted);

        let cam_explicit_avoid = score_release_with_bad_groups(
            "Dune.Part.Two.2024.HDCAM.x264-1XBET",
            None,
            None,
            &profile,
            &ruleset,
            &bad_groups,
        );
        assert_eq!(cam_explicit_avoid.quality, "CAM");
        assert!(!cam_explicit_avoid.accepted);

        let ts = score_release_with_bad_groups(
            "Dune.Part.Two.2024.DVDSCR.x264-COLLECTiVE",
            None,
            None,
            &profile,
            &ruleset,
            &bad_groups,
        );
        assert_eq!(ts.quality, "Telesync");
        assert!(!ts.accepted);

        // BR-DISK / raw disc images are blocked when block_junk is on
        let brdisk = score_release_with_bad_groups(
            "Dune.Part.Two.2024.1080p.BluRay.BDMV.x264-FOO",
            None,
            None,
            &profile,
            &ruleset,
            &bad_groups,
        );
        assert!(!brdisk.accepted);

        // 2. H.265 blocked under h264_only
        let hevc = score_release_with_bad_groups(
            "Dune.Part.Two.2024.1080p.WEB-DL.x265-NTb",
            None,
            None,
            &profile,
            &ruleset,
            &bad_groups,
        );
        assert!(!hevc.accepted);

        // 3. Community bad group MeGusta is blocked
        let bad = score_release_with_bad_groups(
            "Dune.Part.Two.2024.1080p.WEB-DL.x264-MeGusta",
            None,
            None,
            &profile,
            &ruleset,
            &bad_groups,
        );
        assert!(!bad.accepted);

        // 4. Favorite group YTS overrides community bad group block
        let favorite = score_release_with_bad_groups(
            "Dune.Part.Two.2024.1080p.WEB-DL.x264-YTS",
            None,
            None,
            &profile,
            &ruleset,
            &bad_groups,
        );
        assert!(favorite.accepted);
        assert!(favorite.custom_format_score > 0);
    }

    #[test]
    fn quality_groups_share_rank_and_let_score_decide_upgrades() {
        let mut tiers = default_all_tiers(false);
        for t in &mut tiers {
            if t.name == "WEBDL-1080p" || t.name == "WEBRip-1080p" {
                t.allowed = true;
                t.group = Some("WEB 1080p".to_string());
            }
        }
        let flux_cf = CustomFormat {
            id: CustomFormatId::new(200),
            name: "FLUX".to_string(),
            description: None,
            category: "release_group".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "FLUX".to_string(),
                condition_type: "release_group".to_string(),
                pattern: "^FLUX$".to_string(),
                negate: false,
                required: true,
            }],
            source: "custom".to_string(),
            external_id: None,
        };
        let mut format_scores = BTreeMap::new();
        format_scores.insert(flux_cf.id, 600);

        let mut profile = QualityProfile {
            id: QualityProfileId::new(2),
            name: "Grouped WEB 1080p".to_string(),
            media_type: "tv".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "WEB 1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 500,
            min_upgrade_increment: 1,
            qualities: tiers,
            format_scores,
            source: "custom".to_string(),
            external_id: None,
            simple_config: None,
        };
        let ruleset = CompiledRuleset::from_custom_formats(&[flux_cf]);

        let plain_webdl = score_release(
            "Show.S01E01.1080p.WEB-DL.x264-OTHER",
            None,
            None,
            &profile,
            &ruleset,
        );
        let top_webrip = score_release(
            "Show.S01E01.1080p.WEBRip.HDR10.DDP5.1.Atmos.x265-FLUX",
            None,
            None,
            &profile,
            &ruleset,
        );

        assert_eq!(plain_webdl.quality, "WEBDL-1080p");
        assert_eq!(top_webrip.quality, "WEBRip-1080p");
        // Both share the exact same effective rank inside "WEB 1080p"
        assert_eq!(plain_webdl.quality_rank, top_webrip.quality_rank);
        assert!(top_webrip.custom_format_score > plain_webdl.custom_format_score);

        // Higher-scoring WEBRip upgrades lower-scoring WEBDL in the same group
        let upgrade = is_upgrade(&plain_webdl, &top_webrip, &profile);
        assert!(upgrade.should_upgrade, "expected upgrade: {}", upgrade.reason);

        // Removing the group restores strict WEBDL > WEBRip rank order
        for t in &mut profile.qualities {
            t.group = None;
        }
        let ungrouped_webdl = score_release(
            "Show.S01E01.1080p.WEB-DL.x264-OTHER",
            None,
            None,
            &profile,
            &ruleset,
        );
        let ungrouped_webrip = score_release(
            "Show.S01E01.1080p.WEBRip.HDR10.DDP5.1.Atmos.x265-FLUX",
            None,
            None,
            &profile,
            &ruleset,
        );
        assert!(ungrouped_webdl.quality_rank < ungrouped_webrip.quality_rank);
        assert!(!is_upgrade(&ungrouped_webdl, &ungrouped_webrip, &profile).should_upgrade);
    }

    #[test]
    fn size_indexer_flag_and_original_language_cf_specs_evaluate() {
        let size_cf = CustomFormat {
            id: CustomFormatId::new(10),
            name: "Healthy 1080p Size".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "5 to 20 GB".to_string(),
                condition_type: "size".to_string(),
                pattern: "5..20".to_string(),
                negate: false,
                required: true,
            }],
            source: "trash".to_string(),
            external_id: None,
        };
        let fl_cf = CustomFormat {
            id: CustomFormatId::new(11),
            name: "Freeleech".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Freeleech Flag".to_string(),
                condition_type: "indexer_flag".to_string(),
                pattern: "G_Freeleech".to_string(),
                negate: false,
                required: true,
            }],
            source: "trash".to_string(),
            external_id: None,
        };
        let orig_lang_cf = CustomFormat {
            id: CustomFormatId::new(12),
            name: "Original Language".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Original".to_string(),
                condition_type: "language".to_string(),
                pattern: "Original".to_string(),
                negate: false,
                required: true,
            }],
            source: "trash".to_string(),
            external_id: None,
        };

        let mut scores = BTreeMap::new();
        scores.insert(CustomFormatId::new(10), 100);
        scores.insert(CustomFormatId::new(11), 50);
        scores.insert(CustomFormatId::new(12), 200);

        let profile = QualityProfile {
            id: QualityProfileId::new(3),
            name: "CF Test".to_string(),
            media_type: "movies".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 1000,
            min_upgrade_increment: 1,
            qualities: default_all_tiers(true),
            format_scores: scores,
            source: "trash".to_string(),
            external_id: None,
            simple_config: Some(SimpleProfileConfig {
                enabled: false,
                ..Default::default()
            }),
        };

        let ruleset = CompiledRuleset::from_custom_formats(&[size_cf, fl_cf, orig_lang_cf]);
        let flags = vec!["G_Freeleech".to_string()];
        let ctx_match = ScoreContext {
            size_bytes: Some(10 * 1024 * 1024 * 1024), // 10 GB
            runtime_mins: Some(120),
            indexer_flags: &flags,
            original_language: Some("ja"),
            community_bad_groups: &[],
            seadex_match: None,
        };
        let eval_match = score_release_with_context(
            "Spirited.Away.2001.JAPANESE.1080p.BluRay.x264-GROUP",
            &profile,
            &ruleset,
            &ctx_match,
        );
        assert_eq!(eval_match.custom_format_score, 350);

        // Too small (1 GB), no flags, English-only for a Japanese movie -> 0 score
        let ctx_miss = ScoreContext {
            size_bytes: Some(1024 * 1024 * 1024),
            runtime_mins: Some(120),
            indexer_flags: &[],
            original_language: Some("ja"),
            community_bad_groups: &[],
            seadex_match: None,
        };
        let eval_miss = score_release_with_context(
            "Spirited.Away.2001.1080p.BluRay.x264-GROUP",
            &profile,
            &ruleset,
            &ctx_miss,
        );
        assert_eq!(eval_miss.custom_format_score, 0);
    }

    #[test]
    fn proper_and_repack_revisions_upgrade_same_tier_releases() {
        let profile = QualityProfile {
            id: QualityProfileId::new(4),
            name: "1080p".to_string(),
            media_type: "tv".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 10,
            qualities: default_all_tiers(true),
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: Some(SimpleProfileConfig {
                enabled: true,
                ..Default::default()
            }),
        };
        let ruleset = CompiledRuleset::default();

        let initial = score_release(
            "Show.S01E01.1080p.WEB-DL.H.264-NTb",
            None,
            None,
            &profile,
            &ruleset,
        );
        let repack = score_release(
            "Show.S01E01.REPACK.1080p.WEB-DL.H.264-NTb",
            None,
            None,
            &profile,
            &ruleset,
        );
        let decision = is_upgrade(&initial, &repack, &profile);
        assert!(decision.should_upgrade, "expected REPACK upgrade: {}", decision.reason);
        assert!(!is_upgrade(&repack, &initial, &profile).should_upgrade);
    }

    #[test]
    fn select_best_matching_simple_profile_picks_exact_simple_profile_and_ignores_advanced() {
        use crate::quality::apply_simple_stage_groups;

        let make_profile = |id: i64, name: &str, allowed: &[&str], cutoff: &str, is_simple: bool| {
            let mut tiers = default_all_tiers(false);
            for t in &mut tiers {
                if allowed.contains(&t.name.as_str()) {
                    t.allowed = true;
                }
            }
            if is_simple {
                apply_simple_stage_groups("movie", &mut tiers);
            }
            QualityProfile {
                id: QualityProfileId::new(id),
                name: name.to_string(),
                media_type: "movie".to_string(),
                upgrade_allowed: true,
                cutoff_quality: cutoff.to_string(),
                min_format_score: 0,
                cutoff_format_score: 0,
                min_upgrade_increment: 1,
                qualities: tiers,
                format_scores: BTreeMap::new(),
                source: if is_simple { "simple" } else { "custom" }.to_string(),
                external_id: None,
                simple_config: is_simple.then(|| SimpleProfileConfig {
                    enabled: true,
                    ..Default::default()
                }),
            }
        };

        let p_1080_web = make_profile(
            1,
            "1080p WEB",
            &["WEBDL-1080p", "WEBRip-1080p", "WEBDL-720p"],
            "WEBDL-1080p",
            true,
        );
        let p_4k_remux = make_profile(
            2,
            "4K Remux",
            &["Remux-2160p", "Bluray-2160p", "WEBDL-2160p", "WEBDL-1080p"],
            "Remux-2160p",
            true,
        );
        let p_advanced = make_profile(
            3,
            "Advanced 4K Remux",
            &["Remux-2160p"],
            "Remux-2160p",
            false,
        );
        let profiles = vec![p_1080_web, p_4k_remux, p_advanced];
        let ruleset = CompiledRuleset::default();

        // 1080p WEBRip matches 1080p WEB (exact stage group cutoff) over 4K Remux
        let matched_1080 = select_best_matching_simple_profile(
            "movie",
            &[ProfileMatchFile {
                release_name: "Dune.2021.1080p.WEBRip.DDP5.1.x264-GRP.mkv",
                quality_tier: Some("WEBRip-1080p"),
                size_bytes: Some(8_000_000_000),
                runtime_mins: Some(155),
                original_language: Some("en"),
            }],
            &profiles,
            &ruleset,
            &[],
            None,
        );
        assert_eq!(matched_1080, Some(QualityProfileId::new(1)));

        // 2160p Remux matches Simple 4K Remux (id 2), ignoring Advanced profile (id 3)
        let matched_4k = select_best_matching_simple_profile(
            "movie",
            &[ProfileMatchFile {
                release_name: "Dune.2021.2160p.UHD.BluRay.REMUX-FraMeSToR.mkv",
                quality_tier: Some("Remux-2160p"),
                size_bytes: Some(65_000_000_000),
                runtime_mins: Some(155),
                original_language: Some("en"),
            }],
            &profiles,
            &ruleset,
            &[],
            None,
        );
        assert_eq!(matched_4k, Some(QualityProfileId::new(2)));

        // Unmatched quality falls back to preferred default
        let fallback = select_best_matching_simple_profile(
            "movie",
            &[ProfileMatchFile {
                release_name: "Old.Movie.1999.SDTV.x264-GRP.mkv",
                quality_tier: Some("SDTV"),
                size_bytes: Some(700_000_000),
                runtime_mins: Some(90),
                original_language: Some("en"),
            }],
            &profiles,
            &ruleset,
            &[],
            Some(QualityProfileId::new(1)),
        );
        assert_eq!(fallback, Some(QualityProfileId::new(1)));
    }

    #[test]
    fn invalid_regex_fails_closed_even_when_negated_and_pcre_lookarounds_work() {
        let bad_cf = CustomFormat {
            id: CustomFormatId::new(90),
            name: "Broken CF".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Bad".to_string(),
                condition_type: "release_title".to_string(),
                pattern: "[unclosed".to_string(),
                negate: true,
                required: true,
            }],
            source: "trash".to_string(),
            external_id: None,
        };
        let pcre_cf = CustomFormat {
            id: CustomFormatId::new(91),
            name: "DV Without HDR10".to_string(),
            description: None,
            category: "video_hdr".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "DV no HDR".to_string(),
                condition_type: "release_title".to_string(),
                pattern: r"\bDV\b(?!.*\bHDR10)".to_string(),
                negate: false,
                required: true,
            }],
            source: "trash".to_string(),
            external_id: None,
        };
        let ruleset = CompiledRuleset::from_custom_formats(&[bad_cf, pcre_cf]);
        assert_eq!(ruleset.warnings.len(), 1);
        assert!(!ruleset.custom_formats[0].conditions[0].compiled_pattern.is_valid());

        let dv_only = parse_release_name("Movie.2024.2160p.WEB-DL.DV.H.265-GRP");
        assert!(!matches_custom_format(
            "Movie.2024.2160p.WEB-DL.DV.H.265-GRP",
            &dv_only,
            &ruleset.custom_formats[0]
        ));
        assert!(matches_custom_format(
            "Movie.2024.2160p.WEB-DL.DV.H.265-GRP",
            &dv_only,
            &ruleset.custom_formats[1]
        ));
        let dv_hdr = parse_release_name("Movie.2024.2160p.WEB-DL.DV.HDR10.H.265-GRP");
        assert!(!matches_custom_format(
            "Movie.2024.2160p.WEB-DL.DV.HDR10.H.265-GRP",
            &dv_hdr,
            &ruleset.custom_formats[1]
        ));
    }

    #[test]
    fn remux_matches_both_bluray_source_and_remux_modifier_and_dual_audio_upgrades() {
        let remux_cf = CompiledCustomFormat::compile(CustomFormat {
            id: CustomFormatId::new(92),
            name: "Bluray Remux".to_string(),
            description: None,
            category: "video_hdr".to_string(),
            include_when_renaming: false,
            conditions: vec![
                FormatCondition {
                    name: "Source".to_string(),
                    condition_type: "source".to_string(),
                    pattern: "^BluRay$".to_string(),
                    negate: false,
                    required: true,
                },
                FormatCondition {
                    name: "Remux".to_string(),
                    condition_type: "quality_modifier".to_string(),
                    pattern: "^REMUX$".to_string(),
                    negate: false,
                    required: true,
                },
            ],
            source: "trash".to_string(),
            external_id: None,
        });
        let remux = parse_release_name(
            "Dune.2021.2160p.UHD.BluRay.REMUX.DV.HDR10.TrueHD.Atmos-FraMeSToR",
        );
        assert!(matches_custom_format(
            "Dune.2021.2160p.UHD.BluRay.REMUX.DV.HDR10.TrueHD.Atmos-FraMeSToR",
            &remux,
            &remux_cf
        ));
        assert_eq!(resolve_quality_name(&remux), "Remux-2160p");

        // Simple Dual Audio anime preset must upgrade subbed -> Dual Audio even when stored cutoff == 0
        let dual_cfg = SimpleProfileConfig::for_anime_preset("dual_audio").unwrap();
        let profile = QualityProfile {
            id: QualityProfileId::new(93),
            name: "Anime Dual".to_string(),
            media_type: "anime".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: default_all_tiers(true),
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: Some(SimpleProfileConfig {
                language: "english_only".to_string(),
                ..dual_cfg
            }),
        };
        let ruleset = CompiledRuleset::default();
        let subbed = score_release(
            "[SubsPlease] Frieren - 01 (1080p) [ABC12345].mkv",
            None,
            None,
            &profile,
            &ruleset,
        );
        let dual = score_release(
            "[Judas] Frieren - 01 (1080p) [Dual Audio][HEVC].mkv",
            None,
            None,
            &profile,
            &ruleset,
        );
        assert!(dual.accepted, "Dual Audio must not be rejected by english_only");
        assert!(is_upgrade(&subbed, &dual, &profile).should_upgrade);
    }

    #[test]
    fn unknown_condition_kind_fails_closed_even_when_negated() {
        let cf_pos = CompiledCustomFormat::compile(CustomFormat {
            id: CustomFormatId::new(94),
            name: "Future Spec".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Unknown Spec".to_string(),
                condition_type: "future_radarr_spec".to_string(),
                pattern: "2".to_string(),
                negate: false,
                required: true,
            }],
            source: "trash".to_string(),
            external_id: None,
        });
        let cf_neg = CompiledCustomFormat::compile(CustomFormat {
            id: CustomFormatId::new(95),
            name: "Negated Future Spec".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Unknown Spec".to_string(),
                condition_type: "future_radarr_spec".to_string(),
                pattern: "2".to_string(),
                negate: true,
                required: true,
            }],
            source: "trash".to_string(),
            external_id: None,
        });

        let raw = "Movie.2024.1080p.WEB-DL.x264-GRP";
        let parsed = parse_release_name(raw);
        assert!(!matches_custom_format(raw, &parsed, &cf_pos));
        assert!(!matches_custom_format(raw, &parsed, &cf_neg));
    }

    #[test]
    fn source_condition_does_not_false_match_movie_title_prefix() {
        let cam_cf = CompiledCustomFormat::compile(CustomFormat {
            id: CustomFormatId::new(94),
            name: "CAM Source".to_string(),
            description: None,
            category: "source".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "CAM".to_string(),
                condition_type: "source".to_string(),
                pattern: r"(?i)\bcam\b".to_string(),
                negate: false,
                required: true,
            }],
            source: "trash".to_string(),
            external_id: None,
        });
        let parsed = parse_release_name("Cam.2018.1080p.x264-GRP");
        assert!(
            !matches_custom_format("Cam.2018.1080p.x264-GRP", &parsed, &cam_cf),
            "Source condition must not fall back to raw_title when quality_source is None"
        );
    }
}
