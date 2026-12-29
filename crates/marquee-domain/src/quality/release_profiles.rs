//! Sonarr-style release-profile required/ignored term parsing, validation, and evaluation.
//!
//! Owns `ReleaseProfileRule`, `RegexFlags`, `normalize_terms`, `validate_term`, `parse_regex_literal`,
//! `term_matches`, and `evaluate_release_profiles`. Does *not* own custom-format scoring
//! (`scorer.rs`) or DB persistence (`marquee-core::quality`).
//! Invariant: enforces indexer and tag scoping and compiles `/pattern/[flags]` terms through `CompiledPattern` bounds.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{IndexerId, MediaType, ReleaseProfileId, RuleMediaScope, TagId};

use super::compiled::{CompiledPattern, CompiledRuleset, CompiledTerm};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegexFlags {
    pub case_insensitive: bool,
    pub multi_line: bool,
    pub dot_matches_new_line: bool,
    pub unicode: bool,
}

impl RegexFlags {
    pub const fn case_insensitive_default() -> Self {
        Self {
            case_insensitive: true,
            multi_line: false,
            dot_matches_new_line: false,
            unicode: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ReleaseProfileRule {
    pub id: ReleaseProfileId,
    pub name: String,
    pub enabled: bool,
    pub required: Vec<String>,
    pub ignored: Vec<String>,
    pub indexer_id: Option<IndexerId>,
    #[serde(default)]
    pub media_type: RuleMediaScope,
    pub tag_ids: Vec<TagId>,
}

/// Normalize and deduplicate a list of terms (trimming whitespace and dropping blanks).
pub fn normalize_terms(terms: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::with_capacity(terms.len());
    let mut out = Vec::with_capacity(terms.len());
    for raw in terms {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed) {
            out.push(trimmed.to_string());
        }
    }
    out
}

/// Validate a single release profile term. If written as `/pattern/[flags]`, verify the regex compiles.
pub fn validate_term(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if let Some((pattern, flags)) = parse_regex_literal(trimmed) {
        let compiled = CompiledPattern::compile_with_flags(pattern, flags);
        if let Some(err) = compiled.error() {
            return Err(format!("Invalid regex term `{trimmed}`: {err}"));
        }
    }
    Ok(())
}

pub fn parse_regex_literal(term: &str) -> Option<(&str, RegexFlags)> {
    if !term.starts_with('/') || term.len() < 3 {
        return None;
    }
    let last_slash = term.rfind('/')?;
    if last_slash == 0 {
        return None;
    }
    let pattern = &term[1..last_slash];
    let flags = &term[last_slash + 1..];
    if pattern.is_empty() {
        return None;
    }
    // Only treat as regex literal if trailing flags are valid, bounded, unique regex flag characters.
    if flags.len() > 6 {
        return None;
    }
    let mut seen_flags = [false; 6];
    for c in flags.chars() {
        let idx = match c {
            'i' => 0,
            'c' => 1,
            'm' => 2,
            's' => 3,
            'u' => 4,
            'g' => 5,
            _ => return None,
        };
        if seen_flags[idx] {
            return None;
        }
        seen_flags[idx] = true;
    }
    let case_insensitive = !(flags.contains('c') && !flags.contains('i'));
    Some((
        pattern,
        RegexFlags {
            case_insensitive,
            multi_line: flags.contains('m'),
            dot_matches_new_line: flags.contains('s'),
            unicode: true,
        },
    ))
}

/// Match a release title against a single Release Profile term.
/// Supports `/regex/` or `/regex/i` (case-insensitive by default, `/regex/c` for case-sensitive,
/// plus `/m` and `/s` flags and PCRE lookarounds) as well as plain case-insensitive substring terms.
///
/// For batch evaluations over stored profiles, prefer [`evaluate_release_profiles`] with a
/// pre-compiled [`CompiledRuleset`].
pub fn term_matches(title: &str, raw_term: &str) -> bool {
    let compiled = CompiledTerm::compile(raw_term);
    if compiled.is_empty() {
        return false;
    }
    let low = compiled.is_plain_lower().then(|| title.to_lowercase());
    compiled.is_match(title, low.as_deref())
}

/// Evaluate all applicable enabled Release Profiles in `ruleset` against a release title.
/// Returns a list of human-readable rejection reasons (empty = accepted).
pub fn evaluate_release_profiles(
    title: &str,
    indexer_id: Option<IndexerId>,
    item_tags: &[TagId],
    ruleset: &CompiledRuleset,
) -> Vec<String> {
    evaluate_release_profiles_for_media_type(title, indexer_id, item_tags, None, ruleset)
}

/// Evaluate all applicable enabled Release Profiles in `ruleset` scoped to `media_type`.
/// Profiles whose `media_type` does not match `Some(mt)` are skipped.
pub fn evaluate_release_profiles_for_media_type(
    title: &str,
    indexer_id: Option<IndexerId>,
    item_tags: &[TagId],
    media_type: Option<MediaType>,
    ruleset: &CompiledRuleset,
) -> Vec<String> {
    let mut rejections = Vec::new();
    let mut title_lower: Option<String> = None;

    for compiled in &ruleset.release_profiles {
        let profile = &compiled.rule;
        if !profile.enabled {
            continue;
        }
        if let Some(mt) = media_type
            && !profile.media_type.matches_media_type(mt)
        {
            continue;
        }
        if let Some(scoped_idx) = profile.indexer_id
            && indexer_id != Some(scoped_idx)
        {
            continue;
        }
        if !profile.tag_ids.is_empty() {
            let tag_hit = profile.tag_ids.iter().any(|pt| item_tags.contains(pt));
            if !tag_hit {
                continue;
            }
        }

        let lower_ref = if compiled.has_plain_terms {
            Some(
                title_lower
                    .get_or_insert_with(|| title.to_lowercase())
                    .as_str(),
            )
        } else {
            None
        };

        if !compiled.required.is_empty()
            && !compiled
                .required
                .iter()
                .any(|(_, term)| term.is_match(title, lower_ref))
        {
            let required_labels: Vec<&str> = compiled
                .required
                .iter()
                .map(|(raw, _)| raw.as_str())
                .collect();
            rejections.push(format!(
                "Release profile \"{}\" requires one of: {}",
                profile.name,
                required_labels.join(", ")
            ));
        }

        for (raw_term, term_matcher) in &compiled.ignored {
            match term_matcher.is_match_checked(title, lower_ref) {
                Some(true) => {
                    rejections.push(format!(
                        "Release profile \"{}\" ignores term: {}",
                        profile.name, raw_term
                    ));
                }
                Some(false) => {}
                None => {
                    rejections.push(format!(
                        "Release profile \"{}\" failed closed on ignored term: {}",
                        profile.name, raw_term
                    ));
                }
            }
        }
    }

    rejections
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(
        id: i64,
        name: &str,
        required: &[&str],
        ignored: &[&str],
        indexer_id: Option<IndexerId>,
        tag_ids: &[i64],
    ) -> ReleaseProfileRule {
        ReleaseProfileRule {
            id: ReleaseProfileId::new(id),
            name: name.to_string(),
            enabled: true,
            required: required.iter().map(|s| (*s).to_string()).collect(),
            ignored: ignored.iter().map(|s| (*s).to_string()).collect(),
            indexer_id,
            media_type: RuleMediaScope::Any,
            tag_ids: tag_ids.iter().copied().map(TagId::new).collect(),
        }
    }

    #[test]
    fn required_and_ignored_plain_and_regex_terms() {
        let profiles = vec![
            rule(
                1,
                "Anime Subs",
                &["SubsPlease", "/erai[-.]raws/i"],
                &["/\\bRAW\\b/"],
                None,
                &[10],
            ),
            rule(2, "No Hardsubs", &[], &["KORSUB", "HC"], None, &[]),
        ];
        let ruleset = CompiledRuleset::from_release_profiles(&profiles);

        // Matches required + no ignored
        let r1 = evaluate_release_profiles(
            "[Erai-raws] Frieren - 01 [1080p].mkv",
            Some(IndexerId::new(1)),
            &[TagId::new(10)],
            &ruleset,
        );
        assert!(r1.is_empty(), "expected accept, got {r1:?}");

        // Fails required for anime-tagged item
        let r2 = evaluate_release_profiles(
            "[RandomGroup] Frieren - 01 [1080p].mkv",
            Some(IndexerId::new(1)),
            &[TagId::new(10)],
            &ruleset,
        );
        assert_eq!(r2.len(), 1);
        assert!(r2[0].contains("requires one of"));

        // Non-anime item skips anime-tagged profile, but hits global ignored rule
        let r3 = evaluate_release_profiles(
            "Dune.Part.Two.2024.1080p.KORSUB.WEBRip",
            Some(IndexerId::new(1)),
            &[TagId::new(20)],
            &ruleset,
        );
        assert_eq!(r3.len(), 1);
        assert!(r3[0].contains("KORSUB"));
    }

    #[test]
    fn indexer_scoped_and_disabled_profiles() {
        let mut disabled = rule(1, "Disabled", &[], &["1080p"], None, &[]);
        disabled.enabled = false;
        let profiles = vec![
            disabled,
            rule(2, "Nyaa Only", &[], &["HEVC"], Some(IndexerId::new(7)), &[]),
        ];
        let ruleset = CompiledRuleset::from_release_profiles(&profiles);

        // Different indexer is unaffected
        assert!(
            evaluate_release_profiles(
                "Show.S01E01.1080p.HEVC",
                Some(IndexerId::new(8)),
                &[],
                &ruleset,
            )
            .is_empty()
        );
        // Scoped indexer rejects HEVC
        let rej = evaluate_release_profiles(
            "Show.S01E01.1080p.HEVC",
            Some(IndexerId::new(7)),
            &[],
            &ruleset,
        );
        assert_eq!(rej.len(), 1);
        assert!(rej[0].contains("Nyaa Only"));
    }

    #[test]
    fn validates_and_normalizes_terms_with_case_sensitivity() {
        assert!(validate_term("  SubsPlease  ").is_ok());
        assert!(validate_term("/^Show\\.S\\d+E\\d+/c").is_ok());
        assert!(validate_term("/[unclosed/").is_err());

        assert_eq!(
            normalize_terms(&[
                "  SubsPlease ".to_string(),
                "".to_string(),
                "SubsPlease".to_string(),
                "FLUX".to_string(),
            ]),
            vec!["SubsPlease".to_string(), "FLUX".to_string()]
        );

        assert!(term_matches("Show.S01E01.PROPER", "/PROPER/c"));
        assert!(!term_matches("Show.S01E01.proper", "/PROPER/c"));
        assert!(term_matches("Show.S01E01.proper", "/PROPER/i"));

        // Unbalanced parens fail closed; extended (?x) comments compile cleanly.
        assert!(validate_term("/a)|(b/").is_err());
        assert!(!CompiledPattern::compile_with_flags("a)|(b", RegexFlags::case_insensitive_default()).is_valid());
        let verbose = CompiledPattern::compile_with_flags("(?x)foo # comment", RegexFlags::case_insensitive_default());
        assert!(verbose.is_valid());
        assert!(verbose.is_match("FOO"));
    }

    #[test]
    fn ignored_pcre_backtrack_limit_fails_closed() {
        let evil = "/^(?:(?=a)a|aa)+$/";
        assert!(validate_term(evil).is_ok());
        let rp = rule(9, "Backtrack Guard", &[], &[evil], None, &[]);
        let ruleset = CompiledRuleset::from_release_profiles(&[rp]);
        let title = format!("{}!", "a".repeat(40));
        let rej = evaluate_release_profiles(&title, None, &[], &ruleset);
        assert_eq!(rej.len(), 1);

        // Invalid regex in ignored list must also fail closed.
        let bad_rp = rule(10, "Invalid Ignored", &[], &["/[unclosed/"], None, &[]);
        let bad_ruleset = CompiledRuleset::from_release_profiles(&[bad_rp]);
        assert_eq!(
            evaluate_release_profiles("Movie.2026.1080p.WEB-DL", None, &[], &bad_ruleset).len(),
            1
        );
    }

    #[test]
    fn release_profiles_filter_by_media_type() {
        let mut tv_only = rule(1, "TV Only", &[], &["CAM"], None, &[]);
        tv_only.media_type = RuleMediaScope::Series;
        let ruleset = CompiledRuleset::from_release_profiles(&[tv_only]);

        assert!(
            evaluate_release_profiles_for_media_type(
                "Movie.2026.CAM",
                None,
                &[],
                Some(MediaType::Movie),
                &ruleset,
            )
            .is_empty()
        );
        assert_eq!(
            evaluate_release_profiles_for_media_type(
                "Show.S01E01.CAM",
                None,
                &[],
                Some(MediaType::Series),
                &ruleset,
            )
            .len(),
            1
        );
    }
}
