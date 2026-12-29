//! Simple Lifecycle Mode household language policy, context-aware bad groups, streaming masters, and movie editions.
//!
//! Owns the 4-policy Household + Foreign Audio truth table (blocking unrelated 3rd-language dubs),
//! compact/HEVC/daily safe-encoder exemptions from community bad-group lists, `WEB-DL` + streaming
//! master tie-breakers (`ATVP`/`MA`/`BCORE`/`AMZN`/`NF`/`CR`), and Movie edition preferences.

use crate::parser::ParsedRelease;
use crate::quality::conditions::language_token_matches;
use crate::quality::scorer::{MatchedFormat, normalize_language_code_or_name};

use super::super::{COMPACT_SAFE_ENCODER_GROUPS, SimpleProfileConfig};

/// Returns `true` when `group` is automatically exempted from the community bad-groups blocklist
/// because the profile uses `compact`, `h265`, or `tv_daily` (and `group` is not explicitly in
/// `cfg.avoid_groups`).
pub fn is_compact_safe_group_exempt(cfg: &SimpleProfileConfig, group: &str) -> bool {
    let context_allows = cfg.size_strategy.trim().eq_ignore_ascii_case("compact")
        || cfg.codec.trim().eq_ignore_ascii_case("h265")
        || cfg.archetype.trim().eq_ignore_ascii_case("tv_daily");
    if !context_allows {
        return false;
    }
    let needle = group.trim();
    if cfg
        .avoid_groups
        .iter()
        .any(|g| g.trim().eq_ignore_ascii_case(needle))
    {
        return false;
    }
    COMPACT_SAFE_ENCODER_GROUPS
        .iter()
        .any(|safe| safe.eq_ignore_ascii_case(needle))
}

fn is_multi_or_dual_token(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "multi" | "dual" | "dual-audio" | "dual audio"
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn evaluate_language_groups_and_sources(
    upper: &str,
    parsed: &ParsedRelease,
    cfg: &SimpleProfileConfig,
    community_bad_groups: &[String],
    original_language: Option<&str>,
    languages_explicit: bool,
    score: &mut i32,
    matched: &mut Vec<MatchedFormat>,
    rejections: &mut Vec<String>,
) {
    // 6. Household Primary Language + Foreign Audio Policy
    let primary = normalize_language_code_or_name(&cfg.primary_language)
        .unwrap_or_else(|| {
            let trimmed = cfg.primary_language.trim();
            if trimmed.is_empty() { "English" } else { trimmed }
        });
    let orig = original_language
        .and_then(|raw| normalize_language_code_or_name(raw).or_else(|| Some(raw.trim()).filter(|s| !s.is_empty())))
        .unwrap_or(primary);
    let is_foreign_title = !orig.eq_ignore_ascii_case(primary);

    let has_dual_or_multi = parsed.dual_audio
        || parsed.languages.iter().any(|l| is_multi_or_dual_token(l));
    let explicit_lang_tokens: Vec<&str> = parsed
        .languages
        .iter()
        .map(String::as_str)
        .filter(|l| !is_multi_or_dual_token(l))
        .collect();
    let has_explicit_non_default_tag = explicit_lang_tokens.iter().any(|l| {
        !language_token_matches(l, "English")
    });
    let has_primary_token = explicit_lang_tokens
        .iter()
        .any(|l| language_token_matches(l, primary));
    let has_original_token = explicit_lang_tokens
        .iter()
        .any(|l| language_token_matches(l, orig));

    // The release parser defaults untagged Western filenames to `["English"]`. On a foreign-language
    // title with no explicit foreign-dub tag, avoid misclassifying untagged WEB-DL/BluRay as an
    // English-only dub — treat it as carrying the title's original language `orig`.
    let has_explicit_english_in_title = upper
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| matches!(tok, "ENGLISH" | "ENG" | "DUB" | "DUBBED"));
    let untagged_foreign = is_foreign_title
        && !languages_explicit
        && !has_dual_or_multi
        && !has_explicit_non_default_tag
        && !has_explicit_english_in_title;

    let has_primary = has_dual_or_multi || (has_primary_token && !untagged_foreign);
    let has_original = has_dual_or_multi || has_original_token || untagged_foreign;
    let has_unrelated_third_lang = !has_dual_or_multi
        && explicit_lang_tokens.iter().any(|l| {
            !language_token_matches(l, primary) && !language_token_matches(l, orig)
        })
        && !(untagged_foreign && primary.eq_ignore_ascii_case("English"));

    match cfg.foreign_audio_policy.trim().to_ascii_lowercase().as_str() {
        "require_primary" => {
            if !has_primary {
                let found = if parsed.languages.is_empty() {
                    "unknown".to_string()
                } else {
                    parsed.languages.join(", ")
                };
                rejections.push(format!(
                    "Blocked: Requires {primary} audio (release has {found})"
                ));
            }
        }
        "original_with_subs" => {
            if !is_foreign_title {
                if has_unrelated_third_lang && !has_primary {
                    rejections.push(format!(
                        "Blocked: Non-{primary} release ({})",
                        parsed.languages.join(", ")
                    ));
                } else if has_primary {
                    *score += 100;
                    matched.push(MatchedFormat {
                        id: "simple:primary_lang".to_string(),
                        name: format!("{primary} Audio"),
                        score: 100,
                    });
                }
            } else if has_unrelated_third_lang && !has_original && !has_primary {
                rejections.push(format!(
                    "Blocked: 3rd-language dub ({}) — neither {primary} nor original {orig}",
                    parsed.languages.join(", ")
                ));
            } else if has_original || has_dual_or_multi {
                *score += 150;
                matched.push(MatchedFormat {
                    id: "simple:original_lang".to_string(),
                    name: if has_dual_or_multi {
                        "Dual / Multi Audio".to_string()
                    } else {
                        format!("Original Language ({orig})")
                    },
                    score: 150,
                });
            } else if has_primary {
                *score += 50;
                matched.push(MatchedFormat {
                    id: "simple:primary_lang".to_string(),
                    name: format!("{primary} Dub"),
                    score: 50,
                });
            }
        }
        "prefer_dub" => {
            if has_unrelated_third_lang && !has_original && !has_primary {
                rejections.push(format!(
                    "Blocked: Unrelated foreign dub ({})",
                    parsed.languages.join(", ")
                ));
            } else if is_foreign_title && (has_primary || has_dual_or_multi) {
                *score += 250;
                matched.push(MatchedFormat {
                    id: "simple:prefer_dub".to_string(),
                    name: if has_dual_or_multi {
                        "Dual / Multi Audio".to_string()
                    } else {
                        format!("{primary} Dub")
                    },
                    score: 250,
                });
            } else if is_foreign_title && has_original {
                *score += 75;
                matched.push(MatchedFormat {
                    id: "simple:original_lang".to_string(),
                    name: format!("Original Language ({orig})"),
                    score: 75,
                });
            } else if has_primary || !has_unrelated_third_lang {
                *score += 100;
                matched.push(MatchedFormat {
                    id: "simple:english_prefer".to_string(),
                    name: format!("Prefer {primary}"),
                    score: 100,
                });
            }
        }
        _ => {}
    }

    // 7. Release Groups (with context-aware exemptions for compact/HEVC/daily profiles)
    let is_pre_retail = parsed.quality_source.as_deref().is_some_and(|s| {
        s.eq_ignore_ascii_case("CAM") || s.eq_ignore_ascii_case("Telesync")
    });
    if let Some(group) = parsed
        .release_group
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let is_preferred = cfg
            .prefer_groups
            .iter()
            .any(|g| g.trim().eq_ignore_ascii_case(group));
        let is_explicit_avoid = cfg
            .avoid_groups
            .iter()
            .any(|g| g.trim().eq_ignore_ascii_case(group));
        let is_exempt = is_compact_safe_group_exempt(cfg, group);
        let is_community_bad = !is_pre_retail
            && !is_exempt
            && cfg.block_known_bad_groups
            && community_bad_groups
                .iter()
                .any(|g| g.trim().eq_ignore_ascii_case(group));

        if is_explicit_avoid {
            rejections.push(format!("Blocked release group: {group}"));
        } else if is_preferred {
            *score += 300;
            matched.push(MatchedFormat {
                id: format!("simple:group:{group}"),
                name: format!("Favorite Group ({group})"),
                score: 300,
            });
        } else if is_community_bad {
            rejections.push(format!("Blocked low-quality release group ({group})"));
        }
    }

    // 7b. Prefer untouched WEB-DL over re-encoded WEBRip (+100 major jump, plus minor resolution
    // tie-break inside `tv_daily` Fast-HD so 1080p WEB-DL wins concurrent air-night searches).
    let is_webdl = parsed
        .quality_source
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("WEB-DL"));
    if is_webdl {
        *score += 100;
        matched.push(MatchedFormat {
            id: "simple:webdl".to_string(),
            name: "WEB-DL".to_string(),
            score: 100,
        });
    }
    if cfg.archetype.trim().eq_ignore_ascii_case("tv_daily")
        && parsed
            .resolution
            .as_deref()
            .is_some_and(|r| r.eq_ignore_ascii_case("1080p"))
    {
        *score += 20;
        matched.push(MatchedFormat {
            id: "simple:daily_1080p_tiebreak".to_string(),
            name: "1080p Tie-Breaker".to_string(),
            score: 20,
        });
    }

    // 7c. Gentle Streaming Master tie-breaker (strictly < 100 so NF never churns to ATVP).
    let mut best_stream: Option<(&'static str, i32)> = None;
    for tok in upper.split(|c: char| !c.is_ascii_alphanumeric()) {
        let candidate = match tok {
            "ATVP" | "MA" | "BCORE" => Some((tok_label(tok), 35)),
            "AMZN" | "NF" | "CR" => Some((tok_label(tok), 25)),
            _ => None,
        };
        if let Some((lbl, pts)) = candidate
            && best_stream.is_none_or(|(_, cur)| pts > cur)
        {
            best_stream = Some((lbl, pts));
        }
    }
    if let Some((lbl, pts)) = best_stream {
        *score += pts;
        matched.push(MatchedFormat {
            id: "simple:streaming_service".to_string(),
            name: format!("{lbl} Stream"),
            score: pts,
        });
    }

    // 7d. Optional Movie Edition preference
    let edition_low = parsed
        .edition
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let is_special_edition = !edition_low.is_empty()
        && !edition_low.contains("theatrical")
        && (edition_low.contains("imax")
            || edition_low.contains("director")
            || edition_low.contains("extended")
            || edition_low.contains("criterion")
            || edition_low.contains("open matte")
            || edition_low.contains("unrated")
            || edition_low.contains("ultimate")
            || edition_low.contains("remastered"));
    let is_theatrical = edition_low.contains("theatrical");
    match cfg.edition_preference.trim().to_ascii_lowercase().as_str() {
        "prefer_special" if is_special_edition => {
            *score += 150;
            matched.push(MatchedFormat {
                id: "simple:edition_special".to_string(),
                name: parsed.edition.clone().unwrap_or_else(|| "Special Edition".to_string()),
                score: 150,
            });
        }
        "prefer_theatrical" => {
            if is_theatrical {
                *score += 150;
                matched.push(MatchedFormat {
                    id: "simple:edition_theatrical".to_string(),
                    name: "Theatrical Cut".to_string(),
                    score: 150,
                });
            } else if is_special_edition {
                *score -= 100;
            }
        }
        _ => {}
    }
}

fn tok_label(tok: &str) -> &'static str {
    match tok {
        "ATVP" => "ATVP",
        "MA" => "MA",
        "BCORE" => "BCORE",
        "AMZN" => "AMZN",
        "NF" => "NF",
        _ => "CR",
    }
}
