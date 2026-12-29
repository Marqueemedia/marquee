//! Custom-format condition evaluator implementing Radarr/Sonarr v3 required/optional group semantics.
//!
//! Owns `matches_custom_format`, `matches_custom_format_with_context`, `normalize_language_code_or_name`,
//! and individual specification matchers (title, group, resolution, source, HDR, codecs, size, flags).
//! Does *not* own regex compilation (`compiled.rs`) or overall profile scoring (`scorer.rs`).
//! Invariant: required conditions AND together; optional conditions OR within a type and AND across types; malformed specs fail closed even when negated.

use crate::parser::ParsedRelease;

use super::compiled::{
    CompiledCondition, CompiledCustomFormat, CompiledLanguageTarget, CompiledSpec, ConditionKind,
    ReleaseTypeTarget, canonicalize_flag_token,
};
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
    let infer_untagged_original = cf
        .format
        .external_id
        .as_deref()
        .is_some_and(|id| id.starts_with("marquee-simple:"));

    for cond in &cf.conditions {
        if cond.condition.required
            && !evaluate_condition(raw_title, parsed, cond, ctx, infer_untagged_original)
        {
            return false;
        }
    }

    let mut builtin_groups: [Option<bool>; 15] = [None; 15];
    let mut other_groups: Vec<(&str, bool)> = Vec::new();

    for cond in &cf.conditions {
        if cond.condition.required {
            continue;
        }
        // Short-circuit optional conditions once another condition of the same type already matched.
        if let Some(idx) = cond.kind.group_index() {
            if builtin_groups[idx] == Some(true) {
                continue;
            }
            let passed = evaluate_condition(raw_title, parsed, cond, ctx, infer_untagged_original);
            builtin_groups[idx] = Some(passed);
        } else {
            let key = cond.kind.group_key();
            if let Some((_, val)) = other_groups.iter_mut().find(|(k, _)| *k == key) {
                if !*val {
                    *val =
                        evaluate_condition(raw_title, parsed, cond, ctx, infer_untagged_original);
                }
            } else {
                let passed =
                    evaluate_condition(raw_title, parsed, cond, ctx, infer_untagged_original);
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

fn is_multi_or_dual_marker(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "multi" | "dual" | "dual-audio" | "dual audio"
    )
}

/// Merges probed container audio language tags (e.g. `ffprobe` ISO-639-2 `"eng"`, `"jpn"`) into
/// canonical parser language names (`"English"`, `"Japanese"`) while preserving filename-parsed
/// `"Multi"` / `"Dual Audio"` markers and synthesizing `"Multi"` when >= 2 distinct languages exist.
pub fn merge_probed_audio_languages(
    existing_parsed: &[String],
    probed: &[String],
) -> Vec<String> {
    let had_dual_or_multi = existing_parsed.iter().any(|l| is_multi_or_dual_marker(l));
    let mut normalized: Vec<String> = Vec::new();
    for existing in existing_parsed {
        if is_multi_or_dual_marker(existing)
            && !normalized.iter().any(|n| n.eq_ignore_ascii_case(existing))
        {
            normalized.push(existing.clone());
        }
    }
    let mut distinct_langs = 0usize;
    for raw_lang in probed {
        let canonical =
            normalize_language_code_or_name(raw_lang).unwrap_or_else(|| raw_lang.trim());
        if !canonical.is_empty()
            && !normalized.iter().any(|n| n.eq_ignore_ascii_case(canonical))
        {
            if !is_multi_or_dual_marker(canonical) {
                distinct_langs += 1;
            }
            normalized.push(canonical.to_string());
        }
    }
    if distinct_langs >= 2
        && !had_dual_or_multi
        && !normalized
            .iter()
            .any(|n| n.eq_ignore_ascii_case("Multi") || n.eq_ignore_ascii_case("Dual Audio"))
    {
        normalized.push("Multi".to_string());
    }
    normalized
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

fn evaluate_condition(
    raw_title: &str,
    parsed: &ParsedRelease,
    cond: &CompiledCondition,
    ctx: &ScoreContext<'_>,
    infer_untagged_original: bool,
) -> bool {
    match &cond.spec {
        CompiledSpec::Size(spec_opt) => {
            let Some(spec) = spec_opt else {
                return false;
            };
            let matched = spec.matches(ctx.size_bytes);
            if cond.condition.negate { !matched } else { matched }
        }
        CompiledSpec::IndexerFlag(expected_opt) => {
            let Some(expected) = expected_opt else {
                return false;
            };
            let matched = !ctx.indexer_flags.is_empty()
                && ctx
                    .indexer_flags
                    .iter()
                    .any(|flag| canonicalize_flag_token(flag) == *expected);
            if cond.condition.negate { !matched } else { matched }
        }
        CompiledSpec::Year(spec_opt) => {
            let Some(spec) = spec_opt else {
                return false;
            };
            let effective_year = parsed.year.or(ctx.release_year);
            let matched = spec.matches(effective_year);
            if cond.condition.negate { !matched } else { matched }
        }
        CompiledSpec::Language(target) => {
            let inferred_orig = ctx
                .original_language
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|raw| normalize_language_code_or_name(raw).unwrap_or(raw));
            let use_inferred_orig = infer_untagged_original
                && inferred_orig.is_some()
                && crate::quality::simple::rules::is_untagged_parser_default_english(
                    raw_title,
                    parsed,
                    ctx.languages_explicit,
                );
            let effective_langs: Vec<&str> = if let (true, Some(orig)) = (use_inferred_orig, inferred_orig) {
                vec![orig]
            } else {
                parsed.languages.iter().map(String::as_str).collect()
            };
            let matched = match target {
                CompiledLanguageTarget::Any => true,
                CompiledLanguageTarget::Original => {
                    if use_inferred_orig {
                        true
                    } else {
                        release_matches_profile_language(parsed, "original", ctx.original_language)
                    }
                }
                CompiledLanguageTarget::Known(expected) => {
                    !effective_langs.is_empty()
                        && effective_langs
                            .iter()
                            .any(|l| language_token_matches(l, expected))
                }
                CompiledLanguageTarget::Raw(pat) => {
                    if effective_langs.is_empty() {
                        false
                    } else if effective_langs
                        .iter()
                        .any(|l| language_token_matches(l, pat))
                    {
                        true
                    } else if !cond.compiled_pattern.is_valid() {
                        return false;
                    } else {
                        let joined = effective_langs.join(" ");
                        let Some(hit) = cond.compiled_pattern.is_match_checked(&joined) else {
                            return false;
                        };
                        hit
                    }
                }
            };
            if cond.condition.negate { !matched } else { matched }
        }
        CompiledSpec::LanguageExcept(target) => {
            let inferred_orig = ctx
                .original_language
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|raw| normalize_language_code_or_name(raw).unwrap_or(raw));
            let effective_langs: Vec<&str> = if infer_untagged_original
                && let Some(orig) = inferred_orig
                && crate::quality::simple::rules::is_untagged_parser_default_english(
                    raw_title,
                    parsed,
                    ctx.languages_explicit,
                )
            {
                vec![orig]
            } else {
                parsed.languages.iter().map(String::as_str).collect()
            };
            let matched = match target {
                CompiledLanguageTarget::Any => false,
                CompiledLanguageTarget::Original => {
                    let expected_lang = inferred_orig.unwrap_or("English");
                    effective_langs
                        .iter()
                        .any(|l| !language_token_matches(l, expected_lang))
                }
                CompiledLanguageTarget::Known(expected_norm) => {
                    !effective_langs.is_empty()
                        && effective_langs
                            .iter()
                            .any(|l| !language_token_matches(l, expected_norm))
                }
                CompiledLanguageTarget::Raw(_) => {
                    if effective_langs.is_empty() {
                        false
                    } else if !cond.compiled_pattern.is_valid() {
                        return false;
                    } else {
                        effective_langs.iter().any(|l| {
                            cond.compiled_pattern
                                .is_match_checked(l)
                                .is_some_and(|hit| !hit)
                        })
                    }
                }
            };
            if cond.condition.negate { !matched } else { matched }
        }
        CompiledSpec::ReleaseType(target_opt) => {
            let Some(target) = target_opt else {
                return false;
            };
            let is_season_pack = parsed.is_batch
                || (parsed.season.is_some()
                    && parsed.episode.is_none()
                    && parsed.episodes.is_empty());
            let is_multi_ep = parsed.episodes.len() > 1;
            let is_single_ep = !is_season_pack
                && !is_multi_ep
                && (parsed.episode.is_some()
                    || parsed.episodes.len() == 1
                    || (parsed.absolute_episode.is_some()
                        && parsed.absolute_episode_end.is_none()));
            let matched = match target {
                ReleaseTypeTarget::SeasonPack => is_season_pack,
                ReleaseTypeTarget::MultiEpisode => is_multi_ep,
                ReleaseTypeTarget::SingleEpisode => is_single_ep,
            };
            if cond.condition.negate { !matched } else { matched }
        }
        CompiledSpec::Unsupported => false,
        CompiledSpec::Regex => {
            if matches!(cond.kind, ConditionKind::Source) {
                let norm_pat = cond.condition.pattern.trim().to_ascii_lowercase();
                let src = parsed.quality_source.as_deref();
                let modifier = parsed.quality_modifier.as_deref();
                let canonical_match = match norm_pat.as_str() {
                    "television" | "tv" | "hdtv" => {
                        Some(src.is_some_and(|s| s.eq_ignore_ascii_case("HDTV")))
                    }
                    "televisionraw" | "tvraw" | "rawhd" => {
                        Some(modifier.is_some_and(|m| m.eq_ignore_ascii_case("RAWHD")))
                    }
                    "blurayraw" | "brdisk" => {
                        Some(modifier.is_some_and(|m| m.eq_ignore_ascii_case("BRDISK")))
                    }
                    "webdl" | "web-dl" => {
                        Some(src.is_some_and(|s| s.eq_ignore_ascii_case("WEB-DL")))
                    }
                    "webrip" | "web-rip" => {
                        Some(src.is_some_and(|s| s.eq_ignore_ascii_case("WEBRip")))
                    }
                    "bluray" | "blu-ray" => {
                        Some(src.is_some_and(|s| s.eq_ignore_ascii_case("BluRay")))
                    }
                    "dvd" => Some(src.is_some_and(|s| s.eq_ignore_ascii_case("DVD"))),
                    "cam" => Some(src.is_some_and(|s| s.eq_ignore_ascii_case("CAM"))),
                    "telesync" => Some(src.is_some_and(|s| s.eq_ignore_ascii_case("Telesync"))),
                    _ => None,
                };
                if let Some(matched) = canonical_match {
                    return if cond.condition.negate { !matched } else { matched };
                }
            }
            if !cond.compiled_pattern.is_valid() {
                return false;
            }
            let is_source = cond.kind.is_source_like();
            let target = match &cond.kind {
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
                | ConditionKind::Other(_) => unreachable!(),
            };

            let matched = match target {
                Some(text) => {
                    let Some(direct) = cond.compiled_pattern.is_match_checked(text) else {
                        return false;
                    };
                    if !direct && is_source && text.contains('-') {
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
