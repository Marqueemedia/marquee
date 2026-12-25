//! Custom-format condition evaluator implementing Radarr/Sonarr v3 required/optional group semantics.
//!
//! Owns `matches_custom_format`, `matches_custom_format_with_context`, `normalize_language_code_or_name`,
//! and individual specification matchers (title, group, resolution, source, HDR, codecs, size, flags).
//! Does *not* own regex compilation (`compiled.rs`) or overall profile scoring (`scorer.rs`).
//! Invariant: required conditions AND together; optional conditions OR within a type and AND across types; malformed specs fail closed even when negated.

use crate::parser::ParsedRelease;

use super::compiled::{CompiledCondition, CompiledCustomFormat, ConditionKind};
use super::scorer::ScoreContext;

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

    let mut builtin_groups: [Option<bool>; 15] = [None; 15];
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

fn map_language_token(low: &str) -> Option<&'static str> {
    match low {
        "en" | "eng" | "english" => Some("English"),
        "ja" | "jpn" | "japanese" => Some("Japanese"),
        "ko" | "kor" | "korean" => Some("Korean"),
        "fr" | "fre" | "fra" | "french" => Some("French"),
        "es" | "spa" | "spanish" => Some("Spanish"),
        "de" | "ger" | "deu" | "german" => Some("German"),
        "it" | "ita" | "italian" => Some("Italian"),
        "zh" | "zho" | "zhtw" | "chi" | "cn" | "cmn" | "yue" | "chinese" | "mandarin"
        | "cantonese" => {
            Some("Chinese")
        }
        "pt-br" | "pt_br" | "ptbr" | "portuguese (brazil)" => Some("Portuguese (Brazil)"),
        "pt" | "por" | "portuguese" => Some("Portuguese"),
        "es-419" | "es-mx" | "es-la" | "es_la" | "spanish (latino)" => Some("Spanish (Latino)"),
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
        "he" | "heb" | "iw" | "hebrew" => Some("Hebrew"),
        "uk" | "ukr" | "ukrainian" => Some("Ukrainian"),
        "ro" | "ron" | "rum" | "romanian" => Some("Romanian"),
        "id" | "ind" | "in" | "indonesian" => Some("Indonesian"),
        "fa" | "fas" | "per" | "persian" | "farsi" => Some("Persian"),
        "sr" | "srp" | "serbian" => Some("Serbian"),
        "hr" | "hrv" | "croatian" => Some("Croatian"),
        "bg" | "bul" | "bulgarian" => Some("Bulgarian"),
        "ta" | "tam" | "tamil" => Some("Tamil"),
        "te" | "tel" | "telugu" => Some("Telugu"),
        "sk" | "slk" | "slo" | "slovak" => Some("Slovak"),
        "sl" | "slv" | "slovenian" => Some("Slovenian"),
        "ms" | "msa" | "may" | "malay" => Some("Malay"),
        "tl" | "tgl" | "fil" | "tagalog" | "filipino" => Some("Tagalog"),
        "ca" | "cat" | "catalan" => Some("Catalan"),
        "is" | "isl" | "ice" | "icelandic" => Some("Icelandic"),
        "lt" | "lit" | "lithuanian" => Some("Lithuanian"),
        "lv" | "lav" | "latvian" => Some("Latvian"),
        "et" | "est" | "estonian" => Some("Estonian"),
        "bn" | "ben" | "bengali" => Some("Bengali"),
        "ml" | "mal" | "malayalam" => Some("Malayalam"),
        "kn" | "kan" | "kannada" => Some("Kannada"),
        "mr" | "mar" | "marathi" => Some("Marathi"),
        "ur" | "urd" | "urdu" => Some("Urdu"),
        "pa" | "pan" | "punjabi" => Some("Punjabi"),
        "nl-be" | "vls" | "flemish" => Some("Flemish"),
        "bs" | "bos" | "bosnian" => Some("Bosnian"),
        "sq" | "sqi" | "alb" | "albanian" => Some("Albanian"),
        "af" | "afr" | "afrikaans" => Some("Afrikaans"),
        "mk" | "mkd" | "mac" | "macedonian" => Some("Macedonian"),
        "si" | "sin" | "sinhala" | "sinhalese" => Some("Sinhala"),
        "gu" | "guj" | "gujarati" => Some("Gujarati"),
        _ => None,
    }
}

/// Normalize ISO 639-1 / ISO 639-2 / BCP-47 language codes or names to canonical language names
/// used by `parser` (e.g. `"ja"` -> `"Japanese"`, `"zh-CN"` -> `"Chinese"`, `"pt_BR"` -> `"Portuguese"`).
pub fn normalize_language_code_or_name(raw: &str) -> Option<&'static str> {
    let low = raw.trim().to_ascii_lowercase();
    if let Some(mapped) = map_language_token(&low) {
        return Some(mapped);
    }
    // Strip BCP-47 region/script subtags (e.g. "zh-cn", "pt-br", "en_us", "es-419")
    if let Some((primary, _)) = low.split_once(['-', '_']) {
        return map_language_token(primary);
    }
    None
}

fn parse_non_neg_finite_f64(raw: &str) -> Option<f64> {
    let val = raw.trim().parse::<f64>().ok()?;
    (val.is_finite() && val >= 0.0).then_some(val)
}

/// Evaluate a `SizeSpecification` condition.
///
/// Returns `None` if `pattern` itself is malformed (empty, non-numeric, negative, NaN/Inf, or
/// inverted range `min > max`) so callers fail closed even when `negate == true`.
/// Returns `Some(false)` when the pattern is valid but `size_bytes` is unavailable.
fn evaluate_size_condition(pattern: &str, size_bytes: Option<u64>) -> Option<bool> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return None;
    }

    let gb = size_bytes.map(|b| b as f64 / (1024.0 * 1024.0 * 1024.0));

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
        return Some(gb.is_some_and(|v| v >= min_gb && v <= max_gb));
    }
    if let Some(rest) = trimmed.strip_prefix(">=") {
        let min_gb = parse_non_neg_finite_f64(rest)?;
        return Some(gb.is_some_and(|v| v >= min_gb));
    }
    if let Some(rest) = trimmed.strip_prefix("<=") {
        let max_gb = parse_non_neg_finite_f64(rest)?;
        return Some(gb.is_some_and(|v| v <= max_gb));
    }
    if let Some(rest) = trimmed.strip_prefix('>') {
        let min_gb = parse_non_neg_finite_f64(rest)?;
        return Some(gb.is_some_and(|v| v > min_gb));
    }
    if let Some(rest) = trimmed.strip_prefix('<') {
        let max_gb = parse_non_neg_finite_f64(rest)?;
        return Some(gb.is_some_and(|v| v < max_gb));
    }
    let min_gb = parse_non_neg_finite_f64(trimmed)?;
    Some(gb.is_some_and(|v| v >= min_gb))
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

/// Evaluate an `IndexerFlagSpecification` condition.
///
/// Returns `None` if `pattern` canonicalizes to empty so callers fail closed even when `negate == true`.
fn evaluate_indexer_flag_condition(pattern: &str, indexer_flags: &[String]) -> Option<bool> {
    let expected = canonicalize_flag_token(pattern);
    if expected.is_empty() {
        return None;
    }
    if indexer_flags.is_empty() {
        return Some(false);
    }
    Some(
        indexer_flags
            .iter()
            .any(|flag| canonicalize_flag_token(flag) == expected),
    )
}

/// Returns `true` when `parsed` satisfies a required profile-level language filter
/// (`"any"`, `"original"`, canonical language name, or regional variant).
pub fn release_matches_profile_language(
    parsed: &ParsedRelease,
    required_lang: &str,
    original_language: Option<&str>,
) -> bool {
    let trimmed = required_lang.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("any") || trimmed == "-1" {
        return true;
    }
    if trimmed.eq_ignore_ascii_case("original") || trimmed == "-2" {
        let expected_lang = match original_language.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => normalize_language_code_or_name(raw).unwrap_or(raw),
            None => "English",
        };
        return parsed.dual_audio
            || parsed.languages.iter().any(|l| {
                language_token_matches(l, expected_lang)
                    || l.eq_ignore_ascii_case("multi")
                    || l.eq_ignore_ascii_case("dual")
                    || l.eq_ignore_ascii_case("dual-audio")
                    || l.eq_ignore_ascii_case("dual audio")
            });
    }
    let expected = normalize_language_code_or_name(trimmed).unwrap_or(trimmed);
    parsed
        .languages
        .iter()
        .any(|l| language_token_matches(l, expected))
}

pub(crate) fn language_token_matches(actual: &str, expected: &str) -> bool {
    if actual.eq_ignore_ascii_case(expected) {
        return true;
    }
    if let Some(norm_actual) = normalize_language_code_or_name(actual)
        && norm_actual.eq_ignore_ascii_case(expected)
    {
        return true;
    }
    // Base language matches regional variants (e.g. "Portuguese" matches "Portuguese (Brazil)").
    if expected.eq_ignore_ascii_case("Portuguese")
        && actual.eq_ignore_ascii_case("Portuguese (Brazil)")
    {
        return true;
    }
    if expected.eq_ignore_ascii_case("Spanish")
        && actual.eq_ignore_ascii_case("Spanish (Latino)")
    {
        return true;
    }
    false
}

fn parse_year_i32(raw: &str) -> Option<i32> {
    let val = raw.trim().parse::<i32>().ok()?;
    (1800..=2200).contains(&val).then_some(val)
}

/// Evaluate a `YearSpecification` condition against a release/item year.
/// Returns `None` on malformed or inverted patterns so callers fail closed even when negated.
fn evaluate_year_condition(pattern: &str, year: Option<i32>) -> Option<bool> {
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
        return Some(year.is_some_and(|y| y >= min_y && y <= max_y));
    }
    if let Some(rest) = trimmed.strip_prefix(">=") {
        let min_y = parse_year_i32(rest)?;
        return Some(year.is_some_and(|y| y >= min_y));
    }
    if let Some(rest) = trimmed.strip_prefix("<=") {
        let max_y = parse_year_i32(rest)?;
        return Some(year.is_some_and(|y| y <= max_y));
    }
    if let Some(rest) = trimmed.strip_prefix('>') {
        let min_y = parse_year_i32(rest)?;
        return Some(year.is_some_and(|y| y > min_y));
    }
    if let Some(rest) = trimmed.strip_prefix('<') {
        let max_y = parse_year_i32(rest)?;
        return Some(year.is_some_and(|y| y < max_y));
    }
    let exact = parse_year_i32(trimmed)?;
    Some(year == Some(exact))
}

fn evaluate_condition(
    raw_title: &str,
    parsed: &ParsedRelease,
    cond: &CompiledCondition,
    ctx: &ScoreContext<'_>,
) -> bool {
    match &cond.kind {
        ConditionKind::Size => {
            let Some(matched) = evaluate_size_condition(&cond.condition.pattern, ctx.size_bytes)
            else {
                return false;
            };
            if cond.condition.negate { !matched } else { matched }
        }
        ConditionKind::IndexerFlag => {
            let Some(matched) =
                evaluate_indexer_flag_condition(&cond.condition.pattern, ctx.indexer_flags)
            else {
                return false;
            };
            if cond.condition.negate { !matched } else { matched }
        }
        ConditionKind::Year => {
            let effective_year = parsed.year.or(ctx.release_year);
            let Some(matched) = evaluate_year_condition(&cond.condition.pattern, effective_year)
            else {
                return false;
            };
            if cond.condition.negate { !matched } else { matched }
        }
        ConditionKind::Language => {
            let pat_trimmed = cond.condition.pattern.trim();
            let pat_low = pat_trimmed.to_ascii_lowercase();
            let matched = if pat_low == "any" || pat_low == "-1" {
                true
            } else if pat_low == "original" || pat_low == "-2" {
                release_matches_profile_language(parsed, "original", ctx.original_language)
            } else if parsed.languages.is_empty() {
                false
            } else if parsed
                .languages
                .iter()
                .any(|l| language_token_matches(l, pat_trimmed))
            {
                true
            } else if !cond.compiled_pattern.is_valid() {
                return false;
            } else {
                let joined = parsed.languages.join(" ");
                let Some(hit) = cond.compiled_pattern.is_match_checked(&joined) else {
                    return false;
                };
                hit
            };
            if cond.condition.negate { !matched } else { matched }
        }
        ConditionKind::LanguageExcept => {
            let pat_trimmed = cond.condition.pattern.trim();
            let pat_low = pat_trimmed.to_ascii_lowercase();
            let matched = if pat_low == "any" || pat_low == "-1" {
                false
            } else if pat_low == "original" || pat_low == "-2" {
                let expected_lang = match ctx.original_language.map(str::trim).filter(|s| !s.is_empty())
                {
                    Some(raw) => normalize_language_code_or_name(raw).unwrap_or(raw),
                    None => "English",
                };
                parsed
                    .languages
                    .iter()
                    .any(|l| !language_token_matches(l, expected_lang))
            } else if parsed.languages.is_empty() {
                false
            } else if let Some(expected_norm) = normalize_language_code_or_name(pat_trimmed) {
                parsed
                    .languages
                    .iter()
                    .any(|l| !language_token_matches(l, expected_norm))
            } else if !cond.compiled_pattern.is_valid() {
                return false;
            } else {
                parsed.languages.iter().any(|l| {
                    cond.compiled_pattern
                        .is_match_checked(l)
                        .is_some_and(|hit| !hit)
                })
            };
            if cond.condition.negate { !matched } else { matched }
        }
        ConditionKind::ReleaseType => {
            let pat_low = cond.condition.pattern.trim().to_ascii_lowercase();
            let is_season_pack = parsed.is_batch
                || (parsed.season.is_some()
                    && parsed.episode.is_none()
                    && parsed.episodes.is_empty());
            let is_multi_ep = parsed.episodes.len() > 1;
            let is_single_ep = !is_season_pack
                && !is_multi_ep
                && (parsed.episode.is_some() || parsed.episodes.len() == 1);
            let matched = match pat_low.replace([' ', '-', '_'], "").as_str() {
                "seasonpack" | "3" => is_season_pack,
                "multiepisode" | "2" => is_multi_ep,
                "singleepisode" | "1" => is_single_ep,
                _ => return false,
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
                ConditionKind::AudioChannels => parsed.audio_channels.as_deref(),
                ConditionKind::VideoCodec => parsed.video_codec.as_deref(),
                ConditionKind::Edition => parsed.edition.as_deref(),
                ConditionKind::Language
                | ConditionKind::LanguageExcept
                | ConditionKind::Size
                | ConditionKind::IndexerFlag
                | ConditionKind::ReleaseType
                | ConditionKind::Year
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
