//! Simple Lifecycle Mode anime preset scoring, `[RAW]`/dub-only blocking, and SeaDex bonuses.
//!
//! Handles `subbed_fast` (blocking `[RAW]` and single-language Dub-only uploads), `dual_audio`,
//! `dub_only` (requiring household language or Dual/Multi), `archival_bd`, and mapped Anime Movies
//! (`is_anime_content = true`) inside standard Movie profiles.

use crate::parser::ParsedRelease;
use crate::quality::SeaDexMatch;
use crate::quality::conditions::language_token_matches;
use crate::quality::scorer::{MatchedFormat, normalize_language_code_or_name};

use super::super::SimpleProfileConfig;
use super::post_title_metadata_region;

fn strip_whitelisted_raw_groups(raw_title: &str) -> String {
    let mut out = String::with_capacity(raw_title.len());
    let bytes = raw_title.as_bytes();
    let lower = raw_title.to_ascii_lowercase();
    let lower_bytes = lower.as_bytes();
    let mut i = 0usize;
    const PATTERNS: &[&[u8]] = &[
        b"erai-raws",
        b"erai.raws",
        b"erai_raws",
        b"erai raws",
        b"tsundere-raws",
        b"tsundere.raws",
        b"tsundere_raws",
        b"tsundere raws",
    ];
    while i < bytes.len() {
        let mut matched_len = 0usize;
        for pat in PATTERNS {
            if lower_bytes[i..].starts_with(pat) {
                let before_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
                let end = i + pat.len();
                let after_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
                if before_ok && after_ok {
                    matched_len = pat.len();
                    break;
                }
            }
        }
        if matched_len > 0 {
            i += matched_len;
        } else {
            let ch = raw_title[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn slice_has_anime_raw_token(upper_slice: &str) -> bool {
    let has_token = upper_slice
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| matches!(tok, "RAW" | "RAWS" | "NOSUB"));
    has_token
        || upper_slice.contains("NO SUB")
        || upper_slice.contains("NO-SUB")
        || upper_slice.contains("NO_SUB")
}

fn has_bracketed_anime_raw_tag(cleaned: &str) -> bool {
    let mut i = 0usize;
    let bytes = cleaned.as_bytes();
    let mut no_close_bracket = false;
    let mut no_close_paren = false;
    while i < bytes.len() {
        let close = match bytes[i] {
            b'[' if !no_close_bracket => b']',
            b'(' if !no_close_paren => b')',
            _ => {
                i += 1;
                continue;
            }
        };
        if let Some(rel_end) = bytes[i + 1..].iter().position(|&b| b == close) {
            let inner = &cleaned[i + 1..i + 1 + rel_end];
            if slice_has_anime_raw_token(&inner.to_ascii_uppercase()) {
                return true;
            }
            i = i + 2 + rel_end;
        } else {
            if close == b']' {
                no_close_bracket = true;
            } else {
                no_close_paren = true;
            }
            i += 1;
        }
    }
    false
}

fn is_single_language_dub_only(raw_title: &str, parsed: &ParsedRelease) -> bool {
    if parsed.dual_audio {
        return false;
    }
    let has_multi_or_dual = parsed.languages.iter().any(|l| {
        matches!(
            l.trim().to_ascii_lowercase().as_str(),
            "multi" | "dual" | "dual-audio" | "dual audio"
        )
    });
    if has_multi_or_dual {
        return false;
    }
    let has_jp = parsed
        .languages
        .iter()
        .any(|l| language_token_matches(l, "Japanese"));
    if has_jp {
        return false;
    }
    let upper = raw_title.to_ascii_uppercase();
    upper
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| matches!(tok, "DUB" | "DUBBED"))
        || upper.contains("ENGLISH DUB")
        || upper.contains("ENG DUB")
}

fn strip_subtitle_language_tags(raw_title: &str) -> String {
    let tokens: Vec<&str> = raw_title
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    let mut kept: Vec<&str> = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    while i < tokens.len() {
        let up = tokens[i].to_ascii_uppercase();
        if matches!(up.as_str(), "SUB" | "SUBS" | "SUBBED" | "MULTISUB" | "MULTISUBS" | "ENGSUB" | "ENGSUBS") {
            // Drop preceding standalone language label like `ENG` / `ENGLISH` / `ES` / `FR`.
            if let Some(prev) = kept.last() {
                let prev_up = prev.to_ascii_uppercase();
                if matches!(
                    prev_up.as_str(),
                    "ENG" | "ENGLISH" | "JPN" | "JAP" | "JAPANESE" | "SPA" | "SPANISH" | "FRE" | "FR" | "FRENCH" | "GER" | "DE" | "GERMAN" | "ITA" | "ITALIAN" | "POR" | "PORTUGUESE" | "RUS" | "RUSSIAN" | "KOR" | "KOREAN" | "CHI" | "CHINESE" | "MULTI" | "SOFT" | "HARD"
                ) {
                    kept.pop();
                }
            }
            i += 1;
            continue;
        }
        kept.push(tokens[i]);
        i += 1;
    }
    kept.join(" ")
}

fn title_mentions_explicit_language(cleaned_title: &str, canonical_lang: &str) -> bool {
    let primary_low = canonical_lang.trim().to_ascii_lowercase();
    let mut tokens = cleaned_title
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty());
    tokens.any(|tok| {
        if tok.len() < 3 && !matches!(tok.to_ascii_uppercase().as_str(), "ES" | "FR" | "DE" | "IT" | "PT" | "RU" | "KO" | "ZH" | "JA" | "NL" | "PL") {
            return false;
        }
        if let Some(norm) = normalize_language_code_or_name(tok) {
            return norm.to_ascii_lowercase() == primary_low;
        }
        false
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn evaluate_anime_and_seadex(
    raw_title: &str,
    parsed: &ParsedRelease,
    cfg: &SimpleProfileConfig,
    seadex_match: Option<&SeaDexMatch>,
    seadex_best_bonus: i32,
    seadex_preferred_bonus: i32,
    is_anime_content: bool,
    languages_explicit: bool,
    score: &mut i32,
    matched: &mut Vec<MatchedFormat>,
    rejections: &mut Vec<String>,
) {
    let effective_dual_audio = parsed.dual_audio || seadex_match.is_some_and(|s| s.dual_audio);
    let preset_opt = cfg
        .anime_preset
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let is_dual_audio_preset = preset_opt.is_some_and(|p| p.eq_ignore_ascii_case("dual_audio"));

    // Block unsubbed [RAW] uploads on Anime presets AND on mapped Anime Movies when block_junk is on.
    if preset_opt.is_some() || (is_anime_content && cfg.block_junk) {
        let cleaned = strip_whitelisted_raw_groups(raw_title);
        let meta_upper = post_title_metadata_region(&cleaned).to_ascii_uppercase();
        if has_bracketed_anime_raw_tag(&cleaned) || slice_has_anime_raw_token(&meta_upper) {
            rejections.push("Blocked: Raw anime release without subtitles".to_string());
        }
    }

    if let Some(preset) = preset_opt {
        match preset.to_ascii_lowercase().as_str() {
            "subbed_fast" => {
                if is_single_language_dub_only(raw_title, parsed) {
                    rejections.push(
                        "Blocked: Dub-only anime release (Weekly Subbed skips single-language dubs)"
                            .to_string(),
                    );
                }
                if parsed.bit_depth == Some(10) {
                    *score += 100;
                    matched.push(MatchedFormat {
                        id: "simple:anime_10bit".to_string(),
                        name: "10-bit".to_string(),
                        score: 100,
                    });
                }
            }
            "dub_only" => {
                let primary = normalize_language_code_or_name(&cfg.primary_language)
                    .unwrap_or("English");
                let cleaned_for_audio = strip_subtitle_language_tags(raw_title);
                let is_english_primary = primary.eq_ignore_ascii_case("English");
                let has_multi_or_dual = effective_dual_audio
                    || parsed.languages.iter().any(|l| {
                        matches!(
                            l.trim().to_ascii_lowercase().as_str(),
                            "multi" | "dual" | "dual-audio" | "dual audio"
                        )
                    });
                let explicit_parsed_match = parsed.languages.iter().any(|l| {
                    language_token_matches(l, primary)
                        && (languages_explicit || !is_english_primary || !raw_title.starts_with('['))
                });
                let explicit_title_lang = title_mentions_explicit_language(&cleaned_for_audio, primary);
                let bare_dub_matches = is_english_primary
                    && cleaned_for_audio
                        .to_ascii_uppercase()
                        .split(|c: char| !c.is_ascii_alphanumeric())
                        .any(|t| matches!(t, "DUB" | "DUBBED"))
                    && !parsed.languages.iter().any(|l| {
                        let low = l.trim().to_ascii_lowercase();
                        !matches!(low.as_str(), "multi" | "dual" | "dual-audio" | "dual audio" | "japanese")
                            && !language_token_matches(l, primary)
                    });
                let has_primary = has_multi_or_dual
                    || (explicit_parsed_match && !(!languages_explicit && raw_title.to_ascii_uppercase().contains("SUB") && !explicit_title_lang && !bare_dub_matches))
                    || explicit_title_lang
                    || bare_dub_matches;
                if !has_primary {
                    rejections.push(format!(
                        "Blocked: Waiting for {primary} Dub or Dual-Audio anime release"
                    ));
                }
                if effective_dual_audio {
                    *score += 2000;
                    matched.push(MatchedFormat {
                        id: "simple:anime_dual_audio".to_string(),
                        name: "Anime Dual Audio".to_string(),
                        score: 2000,
                    });
                }
                if parsed.bit_depth == Some(10) {
                    *score += 100;
                    matched.push(MatchedFormat {
                        id: "simple:anime_10bit".to_string(),
                        name: "10-bit".to_string(),
                        score: 100,
                    });
                }
            }
            "dual_audio" => {
                if effective_dual_audio {
                    *score += 2000;
                    matched.push(MatchedFormat {
                        id: "simple:anime_dual_audio".to_string(),
                        name: "Anime Dual Audio".to_string(),
                        score: 2000,
                    });
                }
                if parsed.uncensored {
                    *score += 150;
                    matched.push(MatchedFormat {
                        id: "simple:anime_uncensored".to_string(),
                        name: "Uncensored".to_string(),
                        score: 150,
                    });
                }
                if parsed.bit_depth == Some(10) {
                    *score += 100;
                    matched.push(MatchedFormat {
                        id: "simple:anime_10bit".to_string(),
                        name: "10-bit".to_string(),
                        score: 100,
                    });
                }
            }
            "archival_bd" => {
                if parsed.bit_depth == Some(10) {
                    *score += 250;
                    matched.push(MatchedFormat {
                        id: "simple:anime_10bit".to_string(),
                        name: "10-bit".to_string(),
                        score: 250,
                    });
                }
                if parsed.uncensored {
                    *score += 200;
                    matched.push(MatchedFormat {
                        id: "simple:anime_uncensored".to_string(),
                        name: "Uncensored".to_string(),
                        score: 200,
                    });
                }
                if effective_dual_audio {
                    *score += 200;
                    matched.push(MatchedFormat {
                        id: "simple:anime_dual_audio".to_string(),
                        name: "Anime Dual Audio".to_string(),
                        score: 200,
                    });
                }
                if parsed
                    .audio_codec
                    .as_deref()
                    .is_some_and(|a| a.eq_ignore_ascii_case("FLAC"))
                {
                    *score += 150;
                    matched.push(MatchedFormat {
                        id: "simple:anime_flac".to_string(),
                        name: "FLAC Audio".to_string(),
                        score: 150,
                    });
                }
            }
            _ => {}
        }
    }

    // Standard Movie Simple profiles automatically apply SeaDex on mapped Anime Movies when a
    // `seadex_match` is provided; Anime profiles strictly honor `cfg.prefer_seadex`.
    let allow_seadex_boost = cfg.allows_seadex_for_content(is_anime_content)
        && (!is_dual_audio_preset || effective_dual_audio);
    if allow_seadex_boost && let Some(sd) = seadex_match {
        if sd.is_best {
            *score = score.saturating_add(seadex_best_bonus);
            matched.push(MatchedFormat {
                id: "simple:seadex_best".to_string(),
                name: "SeaDex Best".to_string(),
                score: seadex_best_bonus,
            });
        } else {
            *score = score.saturating_add(seadex_preferred_bonus);
            matched.push(MatchedFormat {
                id: "simple:seadex_alt".to_string(),
                name: "SeaDex Alt".to_string(),
                score: seadex_preferred_bonus,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_release_name;
    use crate::quality::simple::evaluate_simple_rules_with_context;

    #[test]
    fn dub_only_rejects_eng_sub_and_wrong_household_language_while_accepting_bracketed_primary_dub() {
        let en_dub = SimpleProfileConfig::for_anime_preset("dub_only").unwrap();
        let eng_sub_title = "[SubsPlease] Frieren - 01 (1080p) [ENG SUB].mkv";
        let (_, _, rej_sub) = evaluate_simple_rules_with_context(
            eng_sub_title,
            &parse_release_name(eng_sub_title),
            &en_dub,
            &[],
            Some("ja"),
            None,
            3000,
            1500,
            true,
            false,
        );
        assert!(
            !rej_sub.is_empty(),
            "dub_only must reject ENG SUB Japanese-only release"
        );

        let dual_title = "[Judas] Frieren - 01 [1080p Dual Audio].mkv";
        let (_, _, rej_dual) = evaluate_simple_rules_with_context(
            dual_title,
            &parse_release_name(dual_title),
            &en_dub,
            &[],
            Some("ja"),
            None,
            3000,
            1500,
            true,
            false,
        );
        assert!(rej_dual.is_empty(), "dub_only must accept Dual Audio");

        let mut es_dub = en_dub.clone();
        es_dub.primary_language = "Spanish".to_string();
        let en_only_dub = "Frieren S01E01 1080p English Dub-GRP.mkv";
        let (_, _, rej_wrong_lang) = evaluate_simple_rules_with_context(
            en_only_dub,
            &parse_release_name(en_only_dub),
            &es_dub,
            &[],
            Some("ja"),
            None,
            3000,
            1500,
            true,
            false,
        );
        assert!(
            !rej_wrong_lang.is_empty(),
            "Spanish dub_only must reject English-only dub"
        );

        let mut fr_dub = en_dub;
        fr_dub.primary_language = "French".to_string();
        let bracketed_fr = "[TeamFR] Frieren - 01 [French] 1080p.mkv";
        let (_, _, rej_fr) = evaluate_simple_rules_with_context(
            bracketed_fr,
            &parse_release_name(bracketed_fr),
            &fr_dub,
            &[],
            Some("ja"),
            None,
            3000,
            1500,
            true,
            false,
        );
        assert!(
            rej_fr.is_empty(),
            "French dub_only must accept bracketed French release, got {rej_fr:?}"
        );
    }
}
