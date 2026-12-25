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

#[derive(Debug, Clone)]
pub struct CompiledCondition {
    pub condition: FormatCondition,
    pub kind: ConditionKind,
    pub compiled_pattern: CompiledPattern,
}

impl CompiledCondition {
    pub fn compile(condition: FormatCondition) -> Self {
        let kind = ConditionKind::from_str_lossy(&condition.condition_type);
        let compiled_pattern = if kind.uses_regex() {
            CompiledPattern::compile_case_insensitive(&condition.pattern)
        } else {
            // Size, IndexerFlag, and unknown spec types are evaluated by dedicated parsers,
            // never as regexes; avoid emitting spurious regex compile warnings for them.
            CompiledPattern::Regex(regex::Regex::new("").expect("empty regex is always valid"))
        };
        Self {
            condition,
            kind,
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
        let conditions = format
            .conditions
            .iter()
            .cloned()
            .map(CompiledCondition::compile)
            .collect();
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
