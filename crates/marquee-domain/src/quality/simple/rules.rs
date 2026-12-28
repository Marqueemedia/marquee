//! Simple Lifecycle Mode rule evaluator (codecs, HDR, surround, junk, language, bad groups, anime/SeaDex).
//!
//! Owns `evaluate_simple_rules`, `evaluate_simple_rules_with_bonuses`, and `post_title_metadata_region`.
//! Does *not* own catalog loading (`catalog.rs`) or custom-format compilation (`compiled.rs`).
//! Invariant: matches `DTS-X`/`DTS:X`, all surround layouts (`5.1.2`/`5.1.4`/`7.1.2`/`7.1.4`/`6.0`/`7.0`/`8.0`),
//! bounded `AV1` tokens, and regional language variants via `conditions::language_token_matches`.

use crate::parser::ParsedRelease;

use super::SimpleProfileConfig;
use crate::quality::SeaDexMatch;
use crate::quality::conditions::language_token_matches;
use crate::quality::scorer::{MatchedFormat, normalize_language_code_or_name};

fn is_metadata_boundary_token(tok_upper: &str, token_index: usize) -> bool {
    if matches!(
        tok_upper,
        "2160P"
            | "1080P"
            | "1080I"
            | "720P"
            | "576P"
            | "480P"
            | "4K"
            | "UHD"
            | "BLURAY"
            | "BDRIP"
            | "BRRIP"
            | "WEBDL"
            | "WEBRIP"
            | "HDTV"
            | "DVDRIP"
            | "DVD"
            | "REMUX"
            | "HDCAM"
            | "CAM"
            | "HDTS"
            | "TELESYNC"
            | "DVDSCR"
            | "SCREENER"
            | "WORKPRINT"
            | "X264"
            | "X265"
            | "H264"
            | "H265"
            | "HEVC"
            | "AVC"
            | "AV1"
            | "XVID"
            | "DIVX"
            | "AMZN"
            | "NF"
            | "ATVP"
            | "DSNP"
            | "HMAX"
    ) {
        return true;
    }

    if token_index > 0
        && tok_upper.len() == 4
        && tok_upper.bytes().all(|b| b.is_ascii_digit())
        && let Ok(yr) = tok_upper.parse::<u16>()
        && (1900..=2099).contains(&yr)
    {
        return true;
    }

    let bytes = tok_upper.as_bytes();
    if bytes.len() >= 3
        && bytes[0] == b'S'
        && bytes[1].is_ascii_digit()
        && bytes[2..]
            .iter()
            .all(|b| b.is_ascii_digit() || *b == b'E')
    {
        return true;
    }
    if token_index > 0
        && let Some((left, right)) = tok_upper.split_once('X')
        && !left.is_empty()
        && left.len() <= 2
        && right.len() >= 2
        && right.len() <= 3
        && left.bytes().all(|b| b.is_ascii_digit())
        && right.bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }

    false
}

/// Return the slice of `raw_title` starting at the first release metadata marker so ambiguous
/// tokens like `3D`, `HC`, `ISO`, `HOU`, `SAMPLE`, or `RAW` in titles do not false-positive.
pub(crate) fn post_title_metadata_region(raw_title: &str) -> &str {
    let bytes = raw_title.as_bytes();
    let mut i = 0usize;
    let mut token_index = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && !bytes[i].is_ascii_alphanumeric() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
            i += 1;
        }
        let tok_upper = raw_title[start..i].to_ascii_uppercase();
        if is_metadata_boundary_token(&tok_upper, token_index) {
            return &raw_title[start..];
        }
        token_index += 1;
    }
    ""
}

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

/// Evaluate plain-English Simple Lifecycle Mode rules against a parsed release.
pub fn evaluate_simple_rules(
    raw_title: &str,
    parsed: &ParsedRelease,
    cfg: &SimpleProfileConfig,
    community_bad_groups: &[String],
    original_language: Option<&str>,
    seadex_match: Option<&SeaDexMatch>,
) -> (i32, Vec<MatchedFormat>, Vec<String>) {
    evaluate_simple_rules_with_bonuses(
        raw_title,
        parsed,
        cfg,
        community_bad_groups,
        original_language,
        seadex_match,
        3000,
        1500,
    )
}

/// Evaluate Simple Lifecycle Mode rules with explicit SeaDex Best / Alt score bonuses.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_simple_rules_with_bonuses(
    raw_title: &str,
    parsed: &ParsedRelease,
    cfg: &SimpleProfileConfig,
    community_bad_groups: &[String],
    original_language: Option<&str>,
    seadex_match: Option<&SeaDexMatch>,
    seadex_best_bonus: i32,
    seadex_preferred_bonus: i32,
) -> (i32, Vec<MatchedFormat>, Vec<String>) {
    let mut score = 0i32;
    let mut matched = Vec::new();
    let mut rejections = Vec::new();
    let upper = raw_title.to_ascii_uppercase();

    // 1. Video codec preference
    let codec = parsed
        .video_codec
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_h264 = codec.contains("264") || codec.contains("avc");
    let is_h265 = codec.contains("265") || codec.contains("hevc");
    let is_av1 = codec.contains("av1")
        || upper
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|tok| tok == "AV1");
    let is_other_non_h264 = !codec.is_empty() && !is_h264;

    match cfg.codec.to_ascii_lowercase().as_str() {
        "h264_only" => {
            if is_h265 || is_av1 || is_other_non_h264 {
                rejections.push(format!(
                    "Blocked: H.264 only (release uses {})",
                    parsed.video_codec.as_deref().unwrap_or("non-H.264")
                ));
            } else if is_h264 {
                score += 150;
                matched.push(MatchedFormat {
                    id: "simple:h264".to_string(),
                    name: "H.264".to_string(),
                    score: 150,
                });
            }
        }
        "h264" => {
            if is_h264 {
                score += 150;
                matched.push(MatchedFormat {
                    id: "simple:h264".to_string(),
                    name: "Prefer H.264".to_string(),
                    score: 150,
                });
            }
        }
        "h265" if is_h265 => {
            score += 150;
            matched.push(MatchedFormat {
                id: "simple:h265".to_string(),
                name: "Prefer H.265 / HEVC".to_string(),
                score: 150,
            });
        }
        _ => {}
    }

    // 2. Playback compatibility (AV1 & DV-only without HDR10 fallback)
    if cfg.avoid_incompatible {
        if is_av1 {
            rejections.push("Blocked: AV1 codec (compatibility protection)".to_string());
        }
        let hdr = parsed
            .hdr_format
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_dv_only = (hdr.contains("dolby") || hdr == "dv") && !hdr.contains("hdr10");
        if is_dv_only {
            rejections.push(
                "Blocked: Dolby Vision without HDR10 fallback (compatibility protection)"
                    .to_string(),
            );
        }
    }

    // 3. HDR preference
    if cfg.prefer_hdr
        && let Some(hdr) = parsed.hdr_format.as_deref()
        && !hdr.trim().is_empty()
    {
        score += 200;
        matched.push(MatchedFormat {
            id: "simple:hdr".to_string(),
            name: hdr.to_string(),
            score: 200,
        });
    }

    // 4. Surround / Atmos preference (matches both `DTS:X` from parser and `DTS-X` from ffprobe,
    //    plus all 5.0–8.0 / Atmos bed+height layouts).
    if cfg.prefer_surround {
        let channels = parsed.audio_channels.as_deref().unwrap_or("");
        let is_stereo_or_mono = matches!(channels, "2.0" | "1.0" | "2.1");
        let has_surround_channels = matches!(
            channels,
            "5.0" | "5.1" | "5.1.2" | "5.1.4" | "6.0" | "6.1" | "7.0" | "7.1" | "7.1.2" | "7.1.4" | "8.0"
        );
        let audio = parsed.audio_codec.as_deref().unwrap_or("");
        let a_low = audio.to_ascii_lowercase();
        let is_object_or_hd_surround = a_low.contains("atmos")
            || a_low.contains("truehd")
            || a_low.contains("dts-hd")
            || a_low.contains("dts:x")
            || a_low.contains("dts-x");
        let is_multichannel_codec =
            a_low.contains("ddp") || a_low.contains("eac3") || a_low == "dts" || a_low == "ac3";

        if is_object_or_hd_surround
            || (has_surround_channels && (is_multichannel_codec || !a_low.is_empty()))
            || (!is_stereo_or_mono && (a_low.contains("ddp") || a_low.contains("eac3")))
        {
            score += 150;
            let label = if !audio.is_empty() && !channels.is_empty() {
                format!("{audio} {channels}")
            } else if !audio.is_empty() {
                audio.to_string()
            } else {
                format!("Surround {channels}")
            };
            matched.push(MatchedFormat {
                id: "simple:surround".to_string(),
                name: label,
                score: 150,
            });
        }
    }

    // 5. Junk / hardcoded subs / 3D / raw disc images
    if cfg.block_junk {
        let has_unambiguous_junk_compound = upper
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .any(|tok| {
                matches!(
                    tok,
                    "KORSUB"
                        | "HARDSUB"
                        | "HARDSUBS"
                        | "HSBS"
                        | "H-SBS"
                        | "HALF-SBS"
                        | "HALF-OU"
                        | "3D-SBS"
                        | "3D-OU"
                        | "BR-DISK"
                        | "BRDISK"
                        | "BDMV"
                        | "BD25"
                        | "BD-25"
                        | "BD50"
                        | "BD-50"
                        | "BD66"
                        | "BD100"
                        | "DVD-R"
                        | "DVDR"
                        | "DVD5"
                        | "DVD9"
                        | "BD-ISO"
                )
            });
        let has_unambiguous_junk_split = upper
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|tok| {
                matches!(
                    tok,
                    "KORSUB"
                        | "HARDSUB"
                        | "HARDSUBS"
                        | "HSBS"
                        | "BRDISK"
                        | "BDMV"
                        | "BD25"
                        | "BD50"
                        | "BD66"
                        | "BD100"
                        | "DVDR"
                        | "DVD5"
                        | "DVD9"
                )
            });
        let meta_upper = post_title_metadata_region(raw_title).to_ascii_uppercase();
        let has_meta_ambiguous_junk = meta_upper
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|tok| matches!(tok, "3D" | "HC" | "ISO" | "HOU" | "SAMPLE"));
        let has_iso_ext = upper.ends_with(".ISO");
        if has_unambiguous_junk_compound
            || has_unambiguous_junk_split
            || has_meta_ambiguous_junk
            || has_iso_ext
            || parsed
                .quality_modifier
                .as_deref()
                .is_some_and(|m| m.eq_ignore_ascii_case("BRDISK"))
        {
            rejections.push(
                "Blocked: Hardcoded subtitles, 3D, or raw disc image (BR-DISK/ISO)".to_string(),
            );
        }
    }

    // 6. Language preference
    let is_dual_token = |l: &str| {
        let norm = crate::quality::normalize_language_code_or_name(l).unwrap_or(l.trim());
        matches!(
            norm.to_ascii_lowercase().as_str(),
            "english" | "multi" | "dual" | "dual-audio" | "dual audio"
        )
    };
    let has_english = parsed.dual_audio || parsed.languages.iter().any(|l| is_dual_token(l));
    let has_foreign = parsed.languages.iter().any(|l| !is_dual_token(l));
    let has_dual_or_multi = parsed.dual_audio
        || parsed.languages.iter().any(|l| {
            matches!(
                l.trim().to_ascii_lowercase().as_str(),
                "multi" | "dual" | "dual-audio" | "dual audio"
            )
        });

    match cfg.language.to_ascii_lowercase().as_str() {
        "english_only" => {
            if has_foreign && !has_english {
                rejections.push(format!(
                    "Blocked: Non-English release ({})",
                    parsed.languages.join(", ")
                ));
            }
        }
        "english_prefer" => {
            if has_english || !has_foreign {
                score += 100;
                matched.push(MatchedFormat {
                    id: "simple:english_prefer".to_string(),
                    name: "Prefer English".to_string(),
                    score: 100,
                });
            }
        }
        "original" => {
            if has_dual_or_multi {
                score += 150;
                matched.push(MatchedFormat {
                    id: "simple:dual".to_string(),
                    name: "Dual / Multi Audio".to_string(),
                    score: 150,
                });
            } else if let Some(orig) = original_language.and_then(normalize_language_code_or_name)
                && parsed
                    .languages
                    .iter()
                    .any(|l| language_token_matches(l, orig))
            {
                score += 150;
                matched.push(MatchedFormat {
                    id: "simple:original_lang".to_string(),
                    name: format!("Original Language ({orig})"),
                    score: 150,
                });
            }
        }
        _ => {}
    }

    // 7. Release Groups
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
        let is_community_bad = !is_pre_retail
            && cfg.block_known_bad_groups
            && community_bad_groups
                .iter()
                .any(|g| g.trim().eq_ignore_ascii_case(group));

        if is_explicit_avoid {
            rejections.push(format!("Blocked release group: {group}"));
        } else if is_preferred {
            score += 300;
            matched.push(MatchedFormat {
                id: format!("simple:group:{group}"),
                name: format!("Favorite Group ({group})"),
                score: 300,
            });
        } else if is_community_bad {
            rejections.push(format!("Blocked low-quality release group ({group})"));
        }
    }

    // 7b. Prefer untouched WEB-DL over re-encoded WEBRip when both share a WEB quality group.
    if parsed
        .quality_source
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("WEB-DL"))
    {
        score += 50;
        matched.push(MatchedFormat {
            id: "simple:webdl".to_string(),
            name: "WEB-DL".to_string(),
            score: 50,
        });
    }

    // 8. Anime Simple Lifecycle Presets & Native SeaDex Scoring
    let effective_dual_audio = parsed.dual_audio || seadex_match.is_some_and(|s| s.dual_audio);
    let is_dual_audio_preset = cfg
        .anime_preset
        .as_deref()
        .is_some_and(|p| p.trim().eq_ignore_ascii_case("dual_audio"));

    if let Some(preset) = cfg
        .anime_preset
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let cleaned = strip_whitelisted_raw_groups(raw_title);
        let meta_upper = post_title_metadata_region(&cleaned).to_ascii_uppercase();
        let is_raw_only =
            has_bracketed_anime_raw_tag(&cleaned) || slice_has_anime_raw_token(&meta_upper);
        if is_raw_only {
            rejections.push("Blocked: Raw anime release without subtitles".to_string());
        }

        match preset.to_ascii_lowercase().as_str() {
            "subbed_fast" => {
                if parsed.bit_depth == Some(10) {
                    score += 100;
                    matched.push(MatchedFormat {
                        id: "simple:anime_10bit".to_string(),
                        name: "10-bit".to_string(),
                        score: 100,
                    });
                }
            }
            "dual_audio" => {
                if effective_dual_audio {
                    score += 2000;
                    matched.push(MatchedFormat {
                        id: "simple:anime_dual_audio".to_string(),
                        name: "Anime Dual Audio".to_string(),
                        score: 2000,
                    });
                }
                if parsed.uncensored {
                    score += 150;
                    matched.push(MatchedFormat {
                        id: "simple:anime_uncensored".to_string(),
                        name: "Uncensored".to_string(),
                        score: 150,
                    });
                }
                if parsed.bit_depth == Some(10) {
                    score += 100;
                    matched.push(MatchedFormat {
                        id: "simple:anime_10bit".to_string(),
                        name: "10-bit".to_string(),
                        score: 100,
                    });
                }
            }
            "archival_bd" => {
                if parsed.bit_depth == Some(10) {
                    score += 250;
                    matched.push(MatchedFormat {
                        id: "simple:anime_10bit".to_string(),
                        name: "10-bit".to_string(),
                        score: 250,
                    });
                }
                if parsed.uncensored {
                    score += 200;
                    matched.push(MatchedFormat {
                        id: "simple:anime_uncensored".to_string(),
                        name: "Uncensored".to_string(),
                        score: 200,
                    });
                }
                if effective_dual_audio {
                    score += 200;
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
                    score += 150;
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

    let allow_seadex_boost = cfg.prefer_seadex && (!is_dual_audio_preset || effective_dual_audio);
    if allow_seadex_boost && let Some(sd) = seadex_match {
        if sd.is_best {
            score = score.saturating_add(seadex_best_bonus);
            matched.push(MatchedFormat {
                id: "simple:seadex_best".to_string(),
                name: "SeaDex Best".to_string(),
                score: seadex_best_bonus,
            });
        } else {
            score = score.saturating_add(seadex_preferred_bonus);
            matched.push(MatchedFormat {
                id: "simple:seadex_alt".to_string(),
                name: "SeaDex Alt".to_string(),
                score: seadex_preferred_bonus,
            });
        }
    }

    (score, matched, rejections)
}
