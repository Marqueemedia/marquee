//! Deterministic subtitle candidate scoring, audio-language mismatch gating, and upgrade cutoff.
//!
//! Mirrors Bazarr's Sonarr/Radarr release-token scorer using [`crate::parser::parse_release_name`].
//! Does *not* perform network queries or DB lookups.
//! Invariants: exact `moviehash` matches always auto-win (`score = 120`); edition mismatches on
//! movies incur `-40` to prevent theatrical subs on Extended/Director's Cut releases.

use crate::enums::{HearingImpairedPolicy, MediaType};
use crate::parser::parse_release_name;

use super::lang::subtitle_languages_match;

/// Video file context used to score community subtitle candidates.
#[derive(Debug, Clone)]
pub struct SubtitleTargetContext {
    pub media_type: MediaType,
    pub file_name: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub primary_audio_language: Option<String>,
    pub edition: Option<String>,
    pub quality_source: Option<String>,
    pub release_group: Option<String>,
    pub resolution: Option<String>,
    pub video_codec: Option<String>,
}

/// Desired subtitle slot rule from a `subtitle_profile_items` row.
#[derive(Debug, Clone)]
pub struct SubtitleProfileItemRule {
    pub language: String,
    pub forced: bool,
    pub hearing_impaired: HearingImpairedPolicy,
    pub only_when_audio_mismatch: bool,
    pub min_score: i32,
}

/// Provider candidate metadata fed into [`score_subtitle_candidate`].
#[derive(Debug, Clone)]
pub struct SubtitleCandidateMeta {
    pub language: String,
    pub release_name: String,
    pub forced: bool,
    pub hearing_impaired: bool,
    pub moviehash_match: bool,
    pub matched_by_id: bool,
    pub season: Option<u32>,
    pub episode: Option<u32>,
}

/// Deterministic score breakdown for a single subtitle candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleScoreResult {
    pub score: i32,
    pub exact_hash_match: bool,
    pub meets_threshold: bool,
    pub needs_sdh_strip: bool,
    pub reasons: Vec<String>,
}

/// Returns `true` when a non-forced subtitle slot should be skipped because the video's primary
/// audio stream already matches the requested subtitle language.
pub fn should_skip_slot_for_audio(
    rule: &SubtitleProfileItemRule,
    primary_audio_lang: Option<&str>,
) -> bool {
    if rule.forced || !rule.only_when_audio_mismatch {
        return false;
    }
    let Some(audio) = primary_audio_lang else {
        return false;
    };
    subtitle_languages_match(&rule.language, audio)
}

fn norm_opt(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
}

fn canonical_source_group(raw: Option<&str>) -> Option<&'static str> {
    let s = raw?.to_ascii_lowercase();
    if s.contains("bluray") || s.contains("blu-ray") || s.contains("bdrip") || s.contains("brrip") || s.contains("remux") {
        Some("bluray")
    } else if s.contains("web") || s.contains("amzn") || s.contains("nf") || s.contains("dsnp") || s.contains("atvp") {
        Some("web")
    } else if s.contains("hdtv") || s.contains("pdtv") {
        Some("hdtv")
    } else if s.contains("dvd") {
        Some("dvd")
    } else {
        None
    }
}

/// Scores a subtitle candidate against `target` and `rule`, returning `None` on hard rejection
/// (language, forced, hearing-impaired policy, or TV season/episode mismatch).
pub fn score_subtitle_candidate(
    target: &SubtitleTargetContext,
    rule: &SubtitleProfileItemRule,
    cand: &SubtitleCandidateMeta,
    allow_sdh_strip: bool,
) -> Option<SubtitleScoreResult> {
    if !subtitle_languages_match(&rule.language, &cand.language) {
        return None;
    }
    if cand.forced != rule.forced {
        return None;
    }

    let mut needs_sdh_strip = false;
    match rule.hearing_impaired {
        HearingImpairedPolicy::Only if !cand.hearing_impaired => return None,
        HearingImpairedPolicy::Exclude if cand.hearing_impaired => {
            if allow_sdh_strip {
                needs_sdh_strip = true;
            } else {
                return None;
            }
        }
        _ => {}
    }

    let is_episode = !matches!(target.media_type, MediaType::Movie);
    let cand_parsed = parse_release_name(&cand.release_name);
    let target_parsed = parse_release_name(&target.file_name);

    if is_episode {
        let cand_season = cand
            .season
            .or_else(|| cand_parsed.season.and_then(|v| u32::try_from(v).ok()));
        let cand_episode = cand
            .episode
            .or_else(|| cand_parsed.episode.and_then(|v| u32::try_from(v).ok()));
        if let (Some(ts), Some(cs)) = (target.season, cand_season)
            && ts != cs
        {
            return None;
        }
        if let (Some(te), Some(ce)) = (target.episode, cand_episode)
            && te != ce
        {
            return None;
        }
    }

    if cand.moviehash_match {
        return Some(SubtitleScoreResult {
            score: 120,
            exact_hash_match: true,
            meets_threshold: true,
            needs_sdh_strip,
            reasons: vec!["exact_moviehash".to_string()],
        });
    }

    let mut score = 0i32;
    let mut reasons = Vec::new();

    if cand.matched_by_id {
        let pts = if is_episode { 40 } else { 50 };
        score += pts;
        reasons.push(format!("id_match:+{pts}"));
    }

    if is_episode {
        let cand_season = cand
            .season
            .or_else(|| cand_parsed.season.and_then(|v| u32::try_from(v).ok()));
        let cand_episode = cand
            .episode
            .or_else(|| cand_parsed.episode.and_then(|v| u32::try_from(v).ok()));
        if target.season.is_some()
            && target.season == cand_season
            && target.episode.is_some()
            && target.episode == cand_episode
        {
            score += 30;
            reasons.push("season_episode:+30".to_string());
        }
    }

    let t_src = canonical_source_group(
        target
            .quality_source
            .as_deref()
            .or(target_parsed.quality_source.as_deref()),
    );
    let c_src = canonical_source_group(cand_parsed.quality_source.as_deref());
    if let (Some(ts), Some(cs)) = (t_src, c_src)
        && ts == cs
    {
        score += 20;
        reasons.push(format!("source:{ts}:+20"));
    }

    let t_grp = norm_opt(
        target
            .release_group
            .as_deref()
            .or(target_parsed.release_group.as_deref()),
    );
    let c_grp = norm_opt(cand_parsed.release_group.as_deref());
    if let (Some(tg), Some(cg)) = (t_grp, c_grp)
        && tg == cg
    {
        score += 18;
        reasons.push(format!("release_group:{tg}:+18"));
    }

    if !is_episode {
        let t_ed = norm_opt(target.edition.as_deref().or(target_parsed.edition.as_deref()));
        let c_ed = norm_opt(cand_parsed.edition.as_deref());
        match (t_ed, c_ed) {
            (Some(te), Some(ce)) if te == ce => {
                score += 12;
                reasons.push("edition_match:+12".to_string());
            }
            (Some(_), Some(_)) | (Some(_), None) | (None, Some(_)) => {
                score -= 40;
                reasons.push("edition_mismatch:-40".to_string());
            }
            (None, None) => {}
        }
    }

    let t_res = norm_opt(target.resolution.as_deref().or(target_parsed.resolution.as_deref()));
    let c_res = norm_opt(cand_parsed.resolution.as_deref());
    if let (Some(tr), Some(cr)) = (t_res, c_res)
        && tr == cr
    {
        score += 3;
        reasons.push("resolution:+3".to_string());
    }

    let t_codec = norm_opt(target.video_codec.as_deref().or(target_parsed.video_codec.as_deref()));
    let c_codec = norm_opt(cand_parsed.video_codec.as_deref());
    if let (Some(tc), Some(cc)) = (t_codec, c_codec)
        && tc == cc
    {
        score += 3;
        reasons.push("codec:+3".to_string());
    }

    if matches!(rule.hearing_impaired, HearingImpairedPolicy::Prefer) && cand.hearing_impaired {
        score += 4;
        reasons.push("hi_preferred:+4".to_string());
    }

    if needs_sdh_strip {
        reasons.push("sdh_strip_planned".to_string());
    }

    let clamped = score.clamp(0, 119);
    let default_min = if is_episode { 80 } else { 70 };
    let threshold = if rule.min_score > 0 {
        rule.min_score
    } else {
        default_min
    };

    Some(SubtitleScoreResult {
        score: clamped,
        exact_hash_match: false,
        meets_threshold: clamped >= threshold,
        needs_sdh_strip,
        reasons,
    })
}

/// Returns `true` when an existing subtitle should remain marked upgradeable relative to
/// `upgrade_until_score`.
pub fn is_subtitle_upgradeable(
    score: Option<i32>,
    exact_hash_match: bool,
    upgrade_until_score: i32,
) -> bool {
    if exact_hash_match {
        return false;
    }
    match score {
        Some(s) => s < upgrade_until_score,
        None => true,
    }
}

fn is_hc_neighbor_release_tag(tok: &str) -> bool {
    matches!(
        tok,
        "HDRIP"
            | "WEBRIP"
            | "WEB"
            | "WEBDL"
            | "BLURAY"
            | "BDRIP"
            | "BRRIP"
            | "DVDRIP"
            | "DVDSCR"
            | "HDCAM"
            | "CAM"
            | "HDTS"
            | "TS"
            | "TELESYNC"
            | "HDTC"
            | "TC"
            | "1080P"
            | "720P"
            | "2160P"
            | "480P"
            | "X264"
            | "X265"
            | "H264"
            | "H265"
            | "HEVC"
            | "AVC"
            | "XVID"
            | "DIVX"
            | "AC3"
            | "AAC"
            | "KORSUB"
    )
}

/// Returns `true` when the leaf filename of `raw_filename` carries a hardcoded/burned-in
/// subtitle release tag (`KORSUB`, `HARDSUB`, `HC-SUB`, `HARD-SUB`, `HARDCODED`, `BURNED-IN`,
/// bracketed `[HC]`/`(HC)`, or post-title/release-tag-adjacent `HC`).
///
/// Directory segments are ignored so folder names like `HC/Dune (2024).mkv` do not trigger false
/// positives, and ambiguous `HC`/`HARDCODED` tokens in title position stay `false`.
pub fn has_hardcoded_subtitle_tag(raw_filename: &str) -> bool {
    let leaf = raw_filename
        .rsplit(['/', '\\'])
        .find(|s| !s.is_empty())
        .unwrap_or("")
        .trim();
    if leaf.is_empty() {
        return false;
    }

    let upper = leaf.to_ascii_uppercase();

    // 1. Unambiguous compound tokens anywhere in the leaf filename.
    if upper
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .any(|tok| {
            matches!(
                tok,
                "KORSUB"
                    | "KORSUBS"
                    | "CHISUB"
                    | "CHISUBS"
                    | "CHNSUB"
                    | "CHNSUBS"
                    | "HARDSUB"
                    | "HARDSUBS"
                    | "HARDSUBBED"
                    | "HC-SUB"
                    | "HC-SUBS"
                    | "HCSUB"
                    | "HCSUBS"
                    | "HARD-SUB"
                    | "HARD-SUBS"
                    | "HARD-SUBBED"
            )
        })
    {
        return true;
    }

    let tokens: Vec<&str> = upper
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.iter().any(|tok| {
        matches!(
            *tok,
            "KORSUB"
                | "KORSUBS"
                | "CHISUB"
                | "CHISUBS"
                | "CHNSUB"
                | "CHNSUBS"
                | "HARDSUB"
                | "HARDSUBS"
                | "HARDSUBBED"
                | "HCSUB"
                | "HCSUBS"
        )
    }) {
        return true;
    }
    if tokens.windows(2).any(|w| {
        matches!(
            (w[0], w[1]),
            ("HARD", "SUB" | "SUBS" | "SUBBED")
                | ("HC", "SUB" | "SUBS" | "SUBBED")
                | ("HARDCODED", "SUB" | "SUBS" | "SUBBED")
        )
    }) {
        return true;
    }

    // 2. Explicitly bracketed release tags anywhere in the leaf filename.
    if [
        "[HC]",
        "(HC)",
        "[HARDCODED]",
        "(HARDCODED)",
        "[BURNED-IN]",
        "(BURNED-IN)",
        "[BURNEDIN]",
        "(BURNEDIN)",
    ]
    .iter()
    .any(|marker| upper.contains(marker))
    {
        return true;
    }

    // 3. Post-title metadata region for ambiguous standalone tags.
    let meta_upper = crate::quality::simple::rules::post_title_metadata_region(leaf)
        .to_ascii_uppercase();
    if !meta_upper.is_empty() {
        if meta_upper
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .any(|tok| matches!(tok, "HC" | "HARDCODED" | "BURNED-IN" | "BURNEDIN"))
        {
            return true;
        }
        let meta_tokens: Vec<&str> = meta_upper
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|s| !s.is_empty())
            .collect();
        if meta_tokens
            .iter()
            .any(|tok| matches!(*tok, "HC" | "HARDCODED" | "BURNEDIN"))
            || meta_tokens
                .windows(2)
                .any(|w| matches!((w[0], w[1]), ("BURNED", "IN")))
        {
            return true;
        }
    }

    // 4. Yearless release-tag neighbor fallback for `HC` (e.g. `Movie.Name.HC.HDRip.XviD.mkv`).
    // Deliberately excludes bare years and `i == 0` so `HC.2024.1080p.mkv` stays false.
    for (i, tok) in tokens.iter().enumerate() {
        if i == 0 || *tok != "HC" {
            continue;
        }
        let prev_is_tag = tokens
            .get(i - 1)
            .is_some_and(|t| is_hc_neighbor_release_tag(t));
        let next_is_tag = tokens
            .get(i + 1)
            .is_some_and(|t| is_hc_neighbor_release_tag(t));
        if prev_is_tag || next_is_tag {
            return true;
        }
    }

    false
}
