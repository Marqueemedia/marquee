//! Pre-compiled custom-format and release-profile regex rulesets with ReDoS safety limits.
//!
//! Owns `CompiledRuleset`, `CompiledCustomFormat`, `CompiledCondition`, `CompiledPattern`,
//! `ConditionKind`, and `CompileWarning`. Does *not* evaluate releases against profiles
//! (`conditions.rs`, `scorer.rs`) or fetch external guide rules (`marquee-integrations`).
//! Invariants: linear-time `regex` DFA first, bounded `fancy-regex` fallback (25k backtracks), 4 KiB pattern cap, and fail-closed on `Invalid`.

use regex::RegexBuilder;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::release_profiles::{RegexFlags, ReleaseProfileRule, parse_regex_literal};
use super::{CustomFormat, FormatCondition};

pub const MAX_REGEX_PATTERN_BYTES: usize = 4 * 1024;
const REGEX_SIZE_LIMIT: usize = 2 * 1024 * 1024;
const FANCY_BACKTRACK_LIMIT: usize = 25_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompileWarning {
    pub source: String,
    pub pattern: String,
    pub error: String,
}

#[derive(Debug, Clone)]
pub enum CompiledPattern {
    Regex(regex::Regex),
    Fancy(fancy_regex::Regex),
    Invalid(String),
}

fn build_pcre_flag_prefix(flags: RegexFlags) -> String {
    let mut pos = String::new();
    let mut neg = String::new();
    if flags.case_insensitive {
        pos.push('i');
    } else {
        neg.push('i');
    }
    if flags.multi_line {
        pos.push('m');
    }
    if flags.dot_matches_new_line {
        pos.push('s');
    }
    if !flags.unicode {
        neg.push('u');
    }
    if pos.is_empty() && neg.is_empty() {
        String::new()
    } else if neg.is_empty() {
        format!("(?{pos})")
    } else {
        format!("(?{pos}-{neg})")
    }
}

impl CompiledPattern {
    pub fn compile_case_insensitive(pattern: &str) -> Self {
        Self::compile_with_flags(pattern, RegexFlags::case_insensitive_default())
    }

    /// Compile with linear-time `regex` DFA first, falling back to bounded-backtrack
    /// `fancy-regex` for PCRE lookarounds/backreferences. Oversized or invalid patterns become
    /// [`Self::Invalid`] rather than falling back to literal substring matching or unbounded VMs.
    pub fn compile_with_flags(pattern: &str, flags: RegexFlags) -> Self {
        if pattern.len() > MAX_REGEX_PATTERN_BYTES {
            return Self::Invalid(format!(
                "pattern exceeds maximum length of {MAX_REGEX_PATTERN_BYTES} bytes"
            ));
        }

        match RegexBuilder::new(pattern)
            .case_insensitive(flags.case_insensitive)
            .multi_line(flags.multi_line)
            .dot_matches_new_line(flags.dot_matches_new_line)
            .unicode(flags.unicode)
            .size_limit(REGEX_SIZE_LIMIT)
            .dfa_size_limit(REGEX_SIZE_LIMIT)
            .build()
        {
            Ok(re) => Self::Regex(re),
            Err(dfa_err @ regex::Error::CompiledTooBig(_)) => {
                // Never feed an oversized regex into the PCRE VM fallback.
                Self::Invalid(dfa_err.to_string())
            }
            Err(dfa_err) => {
                let prefix = build_pcre_flag_prefix(flags);
                let fancy_src = if prefix.is_empty() {
                    pattern.to_string()
                } else {
                    format!("{prefix}{pattern}")
                };
                match fancy_regex::RegexBuilder::new(&fancy_src)
                    .backtrack_limit(FANCY_BACKTRACK_LIMIT)
                    .delegate_size_limit(REGEX_SIZE_LIMIT)
                    .delegate_dfa_size_limit(REGEX_SIZE_LIMIT)
                    .build()
                {
                    Ok(re) => Self::Fancy(re),
                    Err(fancy_err) => {
                        Self::Invalid(format!("{dfa_err}; pcre fallback: {fancy_err}"))
                    }
                }
            }
        }
    }

    pub fn is_valid(&self) -> bool {
        !matches!(self, Self::Invalid(_))
    }

    pub fn error(&self) -> Option<&str> {
        match self {
            Self::Invalid(err) => Some(err.as_str()),
            _ => None,
        }
    }

    /// Evaluate pattern match safely. Returns `None` when the pattern is invalid or
    /// exceeds the runtime backtrack limit (callers must fail closed even when negated).
    pub fn is_match_checked(&self, text: &str) -> Option<bool> {
        match self {
            Self::Regex(re) => Some(re.is_match(text)),
            Self::Fancy(re) => re.is_match(text).ok(),
            Self::Invalid(_) => None,
        }
    }

    pub fn is_match(&self, text: &str) -> bool {
        self.is_match_checked(text).unwrap_or(false)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConditionKind {
    ReleaseTitle,
    ReleaseGroup,
    Resolution,
    Source,
    QualityModifier,
    Hdr,
    AudioCodec,
    VideoCodec,
    Edition,
    Language,
    LanguageExcept,
    Size,
    IndexerFlag,
    ReleaseType,
    Year,
    AudioChannels,
    Other(String),
}

impl ConditionKind {
    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "release_title" | "releasetitlespecification" => Self::ReleaseTitle,
            "release_group" | "releasegroupspecification" => Self::ReleaseGroup,
            "resolution" | "resolutionspecification" => Self::Resolution,
            "source" | "sourcespecification" => Self::Source,
            "quality_modifier" | "qualitymodifierspecification" => Self::QualityModifier,
            "hdr" | "hdr_format" => Self::Hdr,
            "audio_codec" => Self::AudioCodec,
            "audio_channels" | "audiochannelsspecification" => Self::AudioChannels,
            "video_codec" => Self::VideoCodec,
            "edition" | "editionspecification" => Self::Edition,
            "language" | "languagespecification" => Self::Language,
            "language_except" => Self::LanguageExcept,
            "size" | "sizespecification" => Self::Size,
            "indexer_flag" | "indexerflagspecification" => Self::IndexerFlag,
            "release_type" | "releasetypespecification" => Self::ReleaseType,
            "year" | "yearspecification" => Self::Year,
            other => Self::Other(other.to_string()),
        }
    }

    /// Grouping key used by Radarr/Sonarr v3 semantics to OR optional conditions within
    /// the same specification type and AND across different specification types.
    pub fn group_key(&self) -> &str {
        match self {
            Self::ReleaseTitle => "release_title",
            Self::ReleaseGroup => "release_group",
            Self::Resolution => "resolution",
            Self::Source => "source",
            Self::QualityModifier => "quality_modifier",
            Self::Hdr => "hdr",
            Self::AudioCodec => "audio_codec",
            Self::AudioChannels => "audio_channels",
            Self::VideoCodec => "video_codec",
            Self::Edition => "edition",
            Self::Language | Self::LanguageExcept => "language",
            Self::Size => "size",
            Self::IndexerFlag => "indexer_flag",
            Self::ReleaseType => "release_type",
            Self::Year => "year",
            Self::Other(other) => other.as_str(),
        }
    }

    pub fn group_index(&self) -> Option<usize> {
        match self {
            Self::ReleaseTitle => Some(0),
            Self::ReleaseGroup => Some(1),
            Self::Resolution => Some(2),
            Self::Source => Some(3),
            Self::QualityModifier => Some(4),
            Self::Hdr => Some(5),
            Self::AudioCodec => Some(6),
            Self::VideoCodec => Some(7),
            Self::Edition => Some(8),
            Self::Language | Self::LanguageExcept => Some(9),
            Self::Size => Some(10),
            Self::IndexerFlag => Some(11),
            Self::ReleaseType => Some(12),
            Self::Year => Some(13),
            Self::AudioChannels => Some(14),
            Self::Other(_) => None,
        }
    }

    pub fn is_source_like(&self) -> bool {
        matches!(self, Self::Source | Self::QualityModifier)
    }

    pub fn uses_regex(&self) -> bool {
        !matches!(
            self,
            Self::Size | Self::IndexerFlag | Self::ReleaseType | Self::Year | Self::Other(_)
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SizeSpec {
    Range { min_gb: f64, max_gb: f64 },
    Gt(f64),
    Gte(f64),
    Lt(f64),
    Lte(f64),
}

impl SizeSpec {
    pub fn matches(self, size_bytes: Option<u64>) -> bool {
        let Some(bytes) = size_bytes else {
            return false;
        };
        let gb = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
        match self {
            Self::Range { min_gb, max_gb } => gb >= min_gb && gb <= max_gb,
            Self::Gt(min_gb) => gb > min_gb,
            Self::Gte(min_gb) => gb >= min_gb,
            Self::Lt(max_gb) => gb < max_gb,
            Self::Lte(max_gb) => gb <= max_gb,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YearSpec {
    Range { min_y: i32, max_y: i32 },
    Exact(i32),
    Gt(i32),
    Gte(i32),
    Lt(i32),
    Lte(i32),
}

impl YearSpec {
    pub fn matches(self, year: Option<i32>) -> bool {
        let Some(y) = year else {
            return false;
        };
        match self {
            Self::Range { min_y, max_y } => y >= min_y && y <= max_y,
            Self::Exact(target) => y == target,
            Self::Gt(min_y) => y > min_y,
            Self::Gte(min_y) => y >= min_y,
            Self::Lt(max_y) => y < max_y,
            Self::Lte(max_y) => y <= max_y,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseTypeTarget {
    SingleEpisode,
    MultiEpisode,
    SeasonPack,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompiledLanguageTarget {
    Any,
    Original,
    Known(&'static str),
    Raw(String),
}

/// Pre-parsed specification payload computed once at `CompiledCondition::compile` time so hot
/// release evaluation avoids per-release string allocations and number parsing.
#[derive(Debug, Clone)]
pub enum CompiledSpec {
    Size(Option<SizeSpec>),
    Year(Option<YearSpec>),
    ReleaseType(Option<ReleaseTypeTarget>),
    IndexerFlag(Option<String>),
    Language(CompiledLanguageTarget),
    LanguageExcept(CompiledLanguageTarget),
    Regex,
    Unsupported,
}

fn parse_non_neg_finite_f64(raw: &str) -> Option<f64> {
    let val = raw.trim().parse::<f64>().ok()?;
    (val.is_finite() && val >= 0.0).then_some(val)
}

/// Parse a `SizeSpecification` pattern (e.g. `"5..20"`, `">=10"`, `"<50"`) into a [`SizeSpec`].
/// Returns `None` on malformed, negative, non-finite, or inverted (`min > max`) inputs.
pub fn parse_size_spec(pattern: &str) -> Option<SizeSpec> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((min_s, max_s)) = trimmed.split_once("..") {
        let min_clean = min_s.trim();
        let max_clean = max_s.trim();
        if min_clean.is_empty() && max_clean.is_empty() {
            return None;
        }
        let min_gb = if min_clean.is_empty() {
            0.0
        } else {
            parse_non_neg_finite_f64(min_clean)?
        };
        let max_gb = if max_clean.is_empty() {
            f64::INFINITY
        } else {
            parse_non_neg_finite_f64(max_clean)?
        };
        if min_gb > max_gb {
            return None;
        }
        return Some(SizeSpec::Range { min_gb, max_gb });
    }
    if let Some(rest) = trimmed.strip_prefix(">=") {
        return Some(SizeSpec::Gte(parse_non_neg_finite_f64(rest)?));
    }
    if let Some(rest) = trimmed.strip_prefix("<=") {
        return Some(SizeSpec::Lte(parse_non_neg_finite_f64(rest)?));
    }
    if let Some(rest) = trimmed.strip_prefix('>') {
        return Some(SizeSpec::Gt(parse_non_neg_finite_f64(rest)?));
    }
    if let Some(rest) = trimmed.strip_prefix('<') {
        return Some(SizeSpec::Lt(parse_non_neg_finite_f64(rest)?));
    }
    Some(SizeSpec::Gte(parse_non_neg_finite_f64(trimmed)?))
}

fn parse_year_i32(raw: &str) -> Option<i32> {
    let val = raw.trim().parse::<i32>().ok()?;
    (1800..=2200).contains(&val).then_some(val)
}

/// Parse a `YearSpecification` pattern (e.g. `"2020..2025"`, `"2024"`, `">=2000"`) into a [`YearSpec`].
/// Returns `None` on malformed, out-of-range, or inverted (`min > max`) inputs.
pub fn parse_year_spec(pattern: &str) -> Option<YearSpec> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((min_s, max_s)) = trimmed.split_once("..") {
        let min_clean = min_s.trim();
        let max_clean = max_s.trim();
        if min_clean.is_empty() && max_clean.is_empty() {
            return None;
        }
        let min_y = if min_clean.is_empty() {
            i32::MIN
        } else {
            parse_year_i32(min_clean)?
        };
        let max_y = if max_clean.is_empty() {
            i32::MAX
        } else {
            parse_year_i32(max_clean)?
        };
        if min_y > max_y {
            return None;
        }
        return Some(YearSpec::Range { min_y, max_y });
    }
    if let Some(rest) = trimmed.strip_prefix(">=") {
        return Some(YearSpec::Gte(parse_year_i32(rest)?));
    }
    if let Some(rest) = trimmed.strip_prefix("<=") {
        return Some(YearSpec::Lte(parse_year_i32(rest)?));
    }
    if let Some(rest) = trimmed.strip_prefix('>') {
        return Some(YearSpec::Gt(parse_year_i32(rest)?));
    }
    if let Some(rest) = trimmed.strip_prefix('<') {
        return Some(YearSpec::Lt(parse_year_i32(rest)?));
    }
    Some(YearSpec::Exact(parse_year_i32(trimmed)?))
}

/// Parse a `ReleaseTypeSpecification` pattern into a [`ReleaseTypeTarget`].
pub fn parse_release_type_spec(pattern: &str) -> Option<ReleaseTypeTarget> {
    let compact = pattern
        .trim()
        .to_ascii_lowercase()
        .replace([' ', '-', '_'], "");
    match compact.as_str() {
        "seasonpack" | "3" => Some(ReleaseTypeTarget::SeasonPack),
        "multiepisode" | "2" => Some(ReleaseTypeTarget::MultiEpisode),
        "singleepisode" | "1" => Some(ReleaseTypeTarget::SingleEpisode),
        _ => None,
    }
}

/// Canonicalize an indexer flag token (`"G_Freeleech"`, `"1"`, `"freeleech"` -> `"freeleech"`).
pub fn canonicalize_flag_token(raw: &str) -> String {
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

fn compile_language_target(pattern: &str) -> CompiledLanguageTarget {
    let trimmed = pattern.trim();
    let low = trimmed.to_ascii_lowercase();
    if low == "any" || low == "-1" {
        CompiledLanguageTarget::Any
    } else if low == "original" || low == "-2" {
        CompiledLanguageTarget::Original
    } else if let Some(norm) = super::conditions::normalize_language_code_or_name(trimmed) {
        CompiledLanguageTarget::Known(norm)
    } else {
        CompiledLanguageTarget::Raw(trimmed.to_string())
    }
}

impl ConditionKind {
    pub(super) fn eval_cost_rank(&self) -> u8 {
        match self {
            Self::Size
            | Self::Year
            | Self::ReleaseType
            | Self::IndexerFlag
            | Self::Resolution
            | Self::Source
            | Self::QualityModifier
            | Self::VideoCodec
            | Self::Hdr
            | Self::AudioCodec
            | Self::AudioChannels
            | Self::Other(_) => 0,
            Self::Language | Self::LanguageExcept => 1,
            Self::Edition => 2,
            Self::ReleaseGroup => 3,
            Self::ReleaseTitle => 4,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompiledCondition {
    pub condition: FormatCondition,
    pub kind: ConditionKind,
    pub spec: CompiledSpec,
    pub compiled_pattern: CompiledPattern,
}

impl CompiledCondition {
    pub fn compile(condition: FormatCondition) -> Self {
        let kind = ConditionKind::from_str_lossy(&condition.condition_type);
        let spec = match &kind {
            ConditionKind::Size => CompiledSpec::Size(parse_size_spec(&condition.pattern)),
            ConditionKind::Year => CompiledSpec::Year(parse_year_spec(&condition.pattern)),
            ConditionKind::ReleaseType => {
                CompiledSpec::ReleaseType(parse_release_type_spec(&condition.pattern))
            }
            ConditionKind::IndexerFlag => {
                let canon = canonicalize_flag_token(&condition.pattern);
                CompiledSpec::IndexerFlag((!canon.is_empty()).then_some(canon))
            }
            ConditionKind::Language => {
                CompiledSpec::Language(compile_language_target(&condition.pattern))
            }
            ConditionKind::LanguageExcept => {
                CompiledSpec::LanguageExcept(compile_language_target(&condition.pattern))
            }
            ConditionKind::Other(_) => CompiledSpec::Unsupported,
            _ => CompiledSpec::Regex,
        };
        let compiled_pattern = if kind.uses_regex() {
            CompiledPattern::compile_case_insensitive(&condition.pattern)
        } else {
            CompiledPattern::Regex(regex::Regex::new("").expect("empty regex is always valid"))
        };
        Self {
            condition,
            kind,
            spec,
            compiled_pattern,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompiledCustomFormat {
    pub format: CustomFormat,
    pub conditions: Vec<CompiledCondition>,
}

impl CompiledCustomFormat {
    pub fn compile(format: CustomFormat) -> Self {
        let mut conditions: Vec<CompiledCondition> = format
            .conditions
            .iter()
            .cloned()
            .map(CompiledCondition::compile)
            .collect();
        // Sort cheap exact/numeric specs before expensive `ReleaseTitle` regexes.
        conditions.sort_by_key(|c| c.kind.eval_cost_rank());
        Self { format, conditions }
    }
}

#[derive(Debug, Clone)]
pub enum CompiledTerm {
    Empty,
    PlainLower(String),
    Pattern(CompiledPattern),
}

impl CompiledTerm {
    pub fn compile(raw_term: &str) -> Self {
        let trimmed = raw_term.trim();
        if trimmed.is_empty() {
            return Self::Empty;
        }
        if let Some((pattern, flags)) = parse_regex_literal(trimmed) {
            return Self::Pattern(CompiledPattern::compile_with_flags(pattern, flags));
        }
        Self::PlainLower(trimmed.to_lowercase())
    }

    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    pub fn is_plain_lower(&self) -> bool {
        matches!(self, Self::PlainLower(_))
    }

    pub fn error(&self) -> Option<&str> {
        match self {
            Self::Pattern(p) => p.error(),
            _ => None,
        }
    }

    pub fn is_match_checked(&self, title: &str, title_lower: Option<&str>) -> Option<bool> {
        match self {
            Self::Empty => Some(false),
            Self::PlainLower(needle) => {
                if needle.is_empty() {
                    return Some(false);
                }
                Some(match title_lower {
                    Some(low) => low.contains(needle),
                    None => {
                        if needle.is_ascii() && title.is_ascii() {
                            let nb = needle.as_bytes();
                            let tb = title.as_bytes();
                            tb.windows(nb.len())
                                .any(|w| w.eq_ignore_ascii_case(nb))
                        } else {
                            title.to_lowercase().contains(needle)
                        }
                    }
                })
            }
            Self::Pattern(pat) => pat.is_match_checked(title),
        }
    }

    pub fn is_match(&self, title: &str, title_lower: Option<&str>) -> bool {
        self.is_match_checked(title, title_lower).unwrap_or(false)
    }
}

#[derive(Debug, Clone)]
pub struct CompiledReleaseProfile {
    pub rule: ReleaseProfileRule,
    pub required: Vec<(String, CompiledTerm)>,
    pub ignored: Vec<(String, CompiledTerm)>,
    pub has_plain_terms: bool,
}

impl CompiledReleaseProfile {
    pub fn compile(rule: ReleaseProfileRule) -> Self {
        let required: Vec<(String, CompiledTerm)> = rule
            .required
            .iter()
            .filter_map(|raw| {
                let trimmed = raw.trim();
                let term = CompiledTerm::compile(trimmed);
                (!term.is_empty()).then(|| (trimmed.to_string(), term))
            })
            .collect();
        let ignored: Vec<(String, CompiledTerm)> = rule
            .ignored
            .iter()
            .filter_map(|raw| {
                let trimmed = raw.trim();
                let term = CompiledTerm::compile(trimmed);
                (!term.is_empty()).then(|| (trimmed.to_string(), term))
            })
            .collect();
        let has_plain_terms = required.iter().any(|(_, t)| t.is_plain_lower())
            || ignored.iter().any(|(_, t)| t.is_plain_lower());
        Self {
            rule,
            required,
            ignored,
            has_plain_terms,
        }
    }
}

/// Pre-compiled ruleset of Custom Formats and Release Profiles.
///
/// Replaces v1's global `OnceLock` regex caches with an explicit value that services
/// compile when rules change and pass into scoring & release-profile evaluation.
#[derive(Debug, Clone, Default)]
pub struct CompiledRuleset {
    pub custom_formats: Vec<CompiledCustomFormat>,
    pub release_profiles: Vec<CompiledReleaseProfile>,
    pub warnings: Vec<CompileWarning>,
}

impl CompiledRuleset {
    pub fn compile(
        custom_formats: &[CustomFormat],
        release_profiles: &[ReleaseProfileRule],
    ) -> Self {
        let compiled_cfs: Vec<CompiledCustomFormat> = custom_formats
            .iter()
            .cloned()
            .map(CompiledCustomFormat::compile)
            .collect();
        let compiled_rps: Vec<CompiledReleaseProfile> = release_profiles
            .iter()
            .cloned()
            .map(CompiledReleaseProfile::compile)
            .collect();

        let mut warnings = Vec::new();
        for ccf in &compiled_cfs {
            for cond in &ccf.conditions {
                if let Some(err) = cond.compiled_pattern.error() {
                    warnings.push(CompileWarning {
                        source: format!("custom_format:{}", ccf.format.name),
                        pattern: cond.condition.pattern.clone(),
                        error: err.to_string(),
                    });
                }
            }
        }
        for crp in &compiled_rps {
            for (raw, term) in crp.required.iter().chain(crp.ignored.iter()) {
                if let Some(err) = term.error() {
                    warnings.push(CompileWarning {
                        source: format!("release_profile:{}", crp.rule.name),
                        pattern: raw.clone(),
                        error: err.to_string(),
                    });
                }
            }
        }

        Self {
            custom_formats: compiled_cfs,
            release_profiles: compiled_rps,
            warnings,
        }
    }

    pub fn from_custom_formats(custom_formats: &[CustomFormat]) -> Self {
        Self::compile(custom_formats, &[])
    }

    pub fn from_release_profiles(release_profiles: &[ReleaseProfileRule]) -> Self {
        Self::compile(&[], release_profiles)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CustomFormatId;

    #[test]
    fn pcre_fallback_preserves_multiline_and_dotall_when_case_sensitive() {
        let cm_flags = RegexFlags {
            case_insensitive: false,
            multi_line: true,
            dot_matches_new_line: false,
            unicode: true,
        };
        let pat_m = CompiledPattern::compile_with_flags(r"^Foo(?=Bar)", cm_flags);
        assert!(pat_m.is_valid());
        assert!(pat_m.is_match("line1\nFooBar"));
        assert!(!pat_m.is_match("line1\nfooBar"));

        let cs_flags = RegexFlags {
            case_insensitive: false,
            multi_line: false,
            dot_matches_new_line: true,
            unicode: true,
        };
        let pat_s = CompiledPattern::compile_with_flags(r"Foo.(?=Bar)", cs_flags);
        assert!(pat_s.is_valid());
        assert!(pat_s.is_match("Foo\nBar"));
        assert!(!pat_s.is_match("foo\nBar"));
    }

    #[test]
    fn rejects_oversized_patterns_and_avoids_size_spec_warnings() {
        let huge = "a".repeat(MAX_REGEX_PATTERN_BYTES + 1);
        let pat = CompiledPattern::compile_case_insensitive(&huge);
        assert!(!pat.is_valid());

        // CompiledTooBig must NOT fall back into fancy_regex
        let too_big = CompiledPattern::compile_case_insensitive("a{100000000}");
        assert!(!too_big.is_valid());

        // Non-regex Size / IndexerFlag specs emit zero regex warnings
        let rs = CompiledRuleset::from_custom_formats(&[CustomFormat {
            id: CustomFormatId::new(1),
            name: "Size Range".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Size".to_string(),
                condition_type: "size".to_string(),
                pattern: "10..50".to_string(),
                negate: false,
                required: true,
            }],
            source: "custom".to_string(),
            external_id: None,
        }]);
        assert!(rs.warnings.is_empty());

        // Manually constructed empty PlainLower never panics on tb.windows(0)
        let empty = CompiledTerm::PlainLower(String::new());
        assert_eq!(empty.is_match_checked("anything", None), Some(false));
    }
}
