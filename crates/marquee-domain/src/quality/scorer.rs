//! Primary release scoring engine evaluating quality tiers, MB/min limits, and custom/simple rules.
//!
//! Owns `ScoreContext`, `MatchedFormat`, `ReleaseEvaluation`, `score_release`,
//! `score_release_with_bad_groups`, and `score_release_with_context`, re-exporting condition and
//! upgrade helpers. Does *not* own condition internals (`conditions.rs`), upgrade decisions
//! (`upgrade.rs`), or Simple Mode rules (`simple.rs`). Invariant: lower `quality_rank` means higher priority.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::parser::{ParsedRelease, parse_release_name};

use super::compiled::CompiledRuleset;
use super::{QualityProfile, SeaDexMatch, effective_tier_rank, resolve_quality_name};

pub use super::conditions::{
    matches_custom_format, matches_custom_format_with_context, normalize_language_code_or_name,
    release_matches_profile_language,
};
pub use super::upgrade::{
    ProfileMatchFile, UpgradeDecision, is_upgrade, select_best_matching_simple_profile,
};

/// Optional contextual metadata passed into release scoring so `SizeSpecification`,
/// `IndexerFlagSpecification`, and `LanguageSpecification` (`Original`) evaluate accurately.
#[derive(Debug, Clone, Default)]
pub struct ScoreContext<'a> {
    pub size_bytes: Option<u64>,
    pub runtime_mins: Option<i32>,
    pub indexer_flags: &'a [String],
    pub original_language: Option<&'a str>,
    pub release_year: Option<i32>,
    pub community_bad_groups: &'a [String],
    pub seadex_match: Option<&'a SeaDexMatch>,
    pub seadex_best_bonus: Option<i32>,
    pub seadex_preferred_bonus: Option<i32>,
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
    /// Absolute distance (in tenths of MB/min) from the tier's `preferred_mb_per_min` target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_size_delta_tenths: Option<u32>,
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
        release_year: None,
        community_bad_groups,
        seadex_match: None,
        seadex_best_bonus: None,
        seadex_preferred_bonus: None,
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
    score_parsed_release_with_context(raw_title, &parsed, profile, ruleset, ctx)
}

/// Evaluate a pre-parsed release (allowing probed `ffprobe` metadata overrides) against a
/// QualityProfile and CompiledRuleset using full `ScoreContext`.
pub fn score_parsed_release_with_context(
    raw_title: &str,
    parsed: &ParsedRelease,
    profile: &QualityProfile,
    ruleset: &CompiledRuleset,
    ctx: &ScoreContext<'_>,
) -> ReleaseEvaluation {
    let parsed = parsed.clone();
    let quality = resolve_quality_name(&parsed);

    let mut rejection_reasons = Vec::new();

    // 1. Check quality tier allow-list and effective (group-aware) rank
    let tier_pos = profile
        .qualities
        .iter()
        .position(|t| t.name.eq_ignore_ascii_case(&quality));

    let (quality_allowed, quality_rank, preferred_size_delta_tenths) = match tier_pos {
        Some(idx) => {
            let tier = &profile.qualities[idx];
            if !tier.allowed {
                rejection_reasons.push(format!(
                    "Quality '{quality}' is not allowed in profile '{}'",
                    profile.name
                ));
            }
            // Optional MB/min size limit check & preferred MB/min distance calculation
            let mut pref_delta = None;
            if let (Some(bytes), Some(mins)) = (ctx.size_bytes, ctx.runtime_mins)
                && mins > 0
            {
                let mb_per_min = (bytes as f64 / (1024.0 * 1024.0)) / (mins as f64);
                if let Some(min_mb) = tier.min_mb_per_min
                    && min_mb.is_finite()
                    && mb_per_min < min_mb
                {
                    rejection_reasons.push(format!(
                        "Size {mb_per_min:.1} MB/min is below minimum {min_mb:.1} MB/min for {quality}"
                    ));
                }
                if let Some(max_mb) = tier.max_mb_per_min
                    && max_mb.is_finite()
                    && max_mb > 0.0
                    && mb_per_min > max_mb
                {
                    rejection_reasons.push(format!(
                        "Size {mb_per_min:.1} MB/min exceeds maximum {max_mb:.1} MB/min for {quality}"
                    ));
                }
                if let Some(pref_mb) = tier.preferred_mb_per_min
                    && pref_mb.is_finite()
                    && pref_mb >= 0.0
                {
                    pref_delta = Some(
                        ((mb_per_min - pref_mb).abs() * 10.0)
                            .round()
                            .clamp(0.0, u32::MAX as f64) as u32,
                    );
                }
            }
            (
                tier.allowed,
                Some(effective_tier_rank(&profile.qualities, idx)),
                pref_delta,
            )
        }
        None => {
            rejection_reasons.push(format!(
                "Quality '{quality}' is not defined in profile '{}'",
                profile.name
            ));
            (false, None, None)
        }
    };

    // 2. Evaluate either Simple Lifecycle Mode rules OR compiled Custom Formats
    let mut matched_formats = Vec::new();
    let mut custom_format_score = 0;

    let seadex_best_bonus = ctx.seadex_best_bonus.unwrap_or(3000);
    let seadex_preferred_bonus = ctx.seadex_preferred_bonus.unwrap_or(1500);

    if let Some(simple_cfg) = profile.simple_config.as_ref().filter(|c| c.enabled) {
        let (s_score, s_matched, s_rejections) = super::simple::evaluate_simple_rules_with_bonuses(
            raw_title,
            &parsed,
            simple_cfg,
            ctx.community_bad_groups,
            ctx.original_language,
            ctx.seadex_match,
            seadex_best_bonus,
            seadex_preferred_bonus,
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
        if let Some(sd) = ctx.seadex_match {
            let bonus = if sd.is_best {
                seadex_best_bonus
            } else {
                seadex_preferred_bonus
            };
            if bonus != 0 {
                custom_format_score = custom_format_score.saturating_add(bonus);
                matched_formats.push(MatchedFormat {
                    id: if sd.is_best {
                        "seadex:best".to_string()
                    } else {
                        "seadex:alt".to_string()
                    },
                    name: if sd.is_best {
                        "SeaDex Best".to_string()
                    } else {
                        "SeaDex Alt".to_string()
                    },
                    score: bonus,
                });
            }
        }

        if custom_format_score < profile.min_format_score {
            rejection_reasons.push(format!(
                "Custom format score ({custom_format_score}) is below minimum ({})",
                profile.min_format_score
            ));
        }

        let prof_lang = profile.language.trim();
        if !prof_lang.is_empty()
            && !prof_lang.eq_ignore_ascii_case("any")
            && !release_matches_profile_language(&parsed, prof_lang, ctx.original_language)
        {
            rejection_reasons.push(format!(
                "Release language does not match profile language '{prof_lang}'"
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
        preferred_size_delta_tenths,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::{CustomFormatId, QualityProfileId};

    use super::*;
    use crate::quality::compiled::CompiledCustomFormat;
    use crate::quality::simple::SimpleProfileConfig;
    use crate::quality::{CustomFormat, FormatCondition, default_all_tiers};

    #[test]
    fn optional_conditions_are_ored_within_type_and_anded_across_types() {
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
            language: "any".to_string(),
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

        let brdisk = score_release_with_bad_groups(
            "Dune.Part.Two.2024.1080p.BluRay.BDMV.x264-FOO",
            None,
            None,
            &profile,
            &ruleset,
            &bad_groups,
        );
        assert!(!brdisk.accepted);

        let hevc = score_release_with_bad_groups(
            "Dune.Part.Two.2024.1080p.WEB-DL.x265-NTb",
            None,
            None,
            &profile,
            &ruleset,
            &bad_groups,
        );
        assert!(!hevc.accepted);

        let bad = score_release_with_bad_groups(
            "Dune.Part.Two.2024.1080p.WEB-DL.x264-MeGusta",
            None,
            None,
            &profile,
            &ruleset,
            &bad_groups,
        );
        assert!(!bad.accepted);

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
            language: "any".to_string(),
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
        assert_eq!(plain_webdl.quality_rank, top_webrip.quality_rank);
        assert!(top_webrip.custom_format_score > plain_webdl.custom_format_score);

        let upgrade = is_upgrade(&plain_webdl, &top_webrip, &profile);
        assert!(upgrade.should_upgrade, "expected upgrade: {}", upgrade.reason);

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
            language: "any".to_string(),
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
            size_bytes: Some(10 * 1024 * 1024 * 1024),
            runtime_mins: Some(120),
            indexer_flags: &flags,
            original_language: Some("ja"),
            ..Default::default()
        };
        let eval_match = score_release_with_context(
            "Spirited.Away.2001.JAPANESE.1080p.BluRay.x264-GROUP",
            &profile,
            &ruleset,
            &ctx_match,
        );
        assert_eq!(eval_match.custom_format_score, 350);

        let ctx_miss = ScoreContext {
            size_bytes: Some(1024 * 1024 * 1024),
            runtime_mins: Some(120),
            original_language: Some("ja"),
            ..Default::default()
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
    fn negated_malformed_size_and_indexer_flag_fail_closed() {
        let bad_size = CompiledCustomFormat::compile(CustomFormat {
            id: CustomFormatId::new(301),
            name: "Bad Size".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Inverted Range".to_string(),
                condition_type: "size".to_string(),
                pattern: "20..5".to_string(),
                negate: true,
                required: true,
            }],
            source: "custom".to_string(),
            external_id: None,
        });
        let bad_size_text = CompiledCustomFormat::compile(CustomFormat {
            id: CustomFormatId::new(302),
            name: "Bad Size Text".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Garbage".to_string(),
                condition_type: "size".to_string(),
                pattern: "abc".to_string(),
                negate: true,
                required: true,
            }],
            source: "custom".to_string(),
            external_id: None,
        });
        let empty_flag = CompiledCustomFormat::compile(CustomFormat {
            id: CustomFormatId::new(303),
            name: "Empty Flag".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Blank".to_string(),
                condition_type: "indexer_flag".to_string(),
                pattern: "   ".to_string(),
                negate: true,
                required: true,
            }],
            source: "custom".to_string(),
            external_id: None,
        });

        let raw = "Movie.2024.1080p.WEB-DL.x264-GRP";
        let parsed = parse_release_name(raw);
        let ctx = ScoreContext {
            size_bytes: Some(10 * 1024 * 1024 * 1024),
            ..Default::default()
        };
        assert!(!matches_custom_format_with_context(raw, &parsed, &bad_size, &ctx));
        assert!(!matches_custom_format_with_context(raw, &parsed, &bad_size_text, &ctx));
        assert!(!matches_custom_format_with_context(raw, &parsed, &empty_flag, &ctx));
    }

    #[test]
    fn language_normalization_handles_bcp47_and_unmapped_original_does_not_alias_english() {
        assert_eq!(normalize_language_code_or_name("zh-CN"), Some("Chinese"));
        assert_eq!(
            normalize_language_code_or_name("pt_BR"),
            Some("Portuguese (Brazil)")
        );
        assert_eq!(normalize_language_code_or_name("ro"), Some("Romanian"));
        assert_eq!(normalize_language_code_or_name("ta"), Some("Tamil"));
        assert_eq!(normalize_language_code_or_name("fa"), Some("Persian"));

        let orig_cf = CompiledCustomFormat::compile(CustomFormat {
            id: CustomFormatId::new(304),
            name: "Original".to_string(),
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
        });

        let en_raw = "Movie.2024.ENGLISH.1080p.WEB-DL.x264-GRP";
        let en_parsed = parse_release_name(en_raw);
        let ctx_unmapped = ScoreContext {
            original_language: Some("zu"),
            ..Default::default()
        };
        assert!(
            !matches_custom_format_with_context(en_raw, &en_parsed, &orig_cf, &ctx_unmapped),
            "Unmapped original language must not silently alias to English"
        );
    }

    #[test]
    fn is_upgrade_replaces_disallowed_or_rejected_current_release() {
        let mut tiers = default_all_tiers(false);
        for t in &mut tiers {
            if matches!(t.name.as_str(), "WEBDL-1080p" | "Bluray-1080p") {
                t.allowed = true;
            }
        }
        let profile = QualityProfile {
            id: QualityProfileId::new(305),
            name: "1080p Only".to_string(),
            media_type: "movie".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: tiers,
            format_scores: BTreeMap::new(),
            source: "simple".to_string(),
            external_id: None,
            simple_config: Some(SimpleProfileConfig {
                enabled: true,
                codec: "h264_only".to_string(),
                ..Default::default()
            }),
        };
        let ruleset = CompiledRuleset::default();

        // Current file is 4K Remux (higher raw rank, but disallowed in 1080p-only profile)
        let disallowed_4k = score_release(
            "Dune.2021.2160p.UHD.BluRay.REMUX.H.264-GRP",
            None,
            None,
            &profile,
            &ruleset,
        );
        assert!(!disallowed_4k.quality_allowed);
        assert!(!disallowed_4k.accepted);

        // Current file is 1080p WEB-DL but HEVC (rejected by h264_only)
        let rejected_hevc = score_release(
            "Dune.2021.1080p.WEB-DL.x265-GRP",
            None,
            None,
            &profile,
            &ruleset,
        );
        assert!(rejected_hevc.quality_allowed);
        assert!(!rejected_hevc.accepted);

        let accepted_1080 = score_release(
            "Dune.2021.1080p.WEB-DL.x264-GRP",
            None,
            None,
            &profile,
            &ruleset,
        );
        assert!(accepted_1080.accepted);

        assert!(is_upgrade(&disallowed_4k, &accepted_1080, &profile).should_upgrade);
        assert!(is_upgrade(&rejected_hevc, &accepted_1080, &profile).should_upgrade);
    }

    #[test]
    fn proper_and_repack_revisions_upgrade_same_tier_releases() {
        let profile = QualityProfile {
            id: QualityProfileId::new(4),
            name: "1080p".to_string(),
            media_type: "tv".to_string(),
            language: "any".to_string(),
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
    fn select_best_matching_simple_profile_picks_exact_simple_profile_and_respects_enabled_and_rules()
    {
        use crate::quality::apply_simple_stage_groups;

        let make_profile =
            |id: i64, name: &str, allowed: &[&str], cutoff: &str, cfg: Option<SimpleProfileConfig>| {
                let mut tiers = default_all_tiers(false);
                for t in &mut tiers {
                    if allowed.contains(&t.name.as_str()) {
                        t.allowed = true;
                    }
                }
                if cfg.as_ref().is_some_and(|c| c.enabled) {
                    apply_simple_stage_groups("movie", &mut tiers);
                }
                QualityProfile {
                    id: QualityProfileId::new(id),
                    name: name.to_string(),
                    media_type: "movie".to_string(),
                    language: "any".to_string(),
                    upgrade_allowed: true,
                    cutoff_quality: cutoff.to_string(),
                    min_format_score: 0,
                    cutoff_format_score: 0,
                    min_upgrade_increment: 1,
                    qualities: tiers,
                    format_scores: BTreeMap::new(),
                    source: if cfg.as_ref().is_some_and(|c| c.enabled) {
                        "simple"
                    } else {
                        "custom"
                    }
                    .to_string(),
                    external_id: None,
                    simple_config: cfg,
                }
            };

        let p_1080_web = make_profile(
            1,
            "1080p WEB",
            &["WEBDL-1080p", "WEBRip-1080p", "WEBDL-720p"],
            "WEBDL-1080p",
            Some(SimpleProfileConfig::default()),
        );
        let p_4k_remux = make_profile(
            2,
            "4K Remux",
            &["Remux-2160p", "Bluray-2160p", "WEBDL-2160p", "WEBDL-1080p"],
            "Remux-2160p",
            Some(SimpleProfileConfig::default()),
        );
        let p_advanced = make_profile(
            3,
            "Advanced 4K Remux",
            &["Remux-2160p"],
            "Remux-2160p",
            None,
        );
        let p_disabled_simple = make_profile(
            4,
            "Disabled Simple 4K",
            &["Remux-2160p"],
            "Remux-2160p",
            Some(SimpleProfileConfig {
                enabled: false,
                ..Default::default()
            }),
        );
        let p_h264_only = make_profile(
            5,
            "1080p H264 Only",
            &["WEBDL-1080p"],
            "WEBDL-1080p",
            Some(SimpleProfileConfig {
                enabled: true,
                codec: "h264_only".to_string(),
                ..Default::default()
            }),
        );
        let profiles = vec![
            p_1080_web,
            p_4k_remux,
            p_advanced,
            p_disabled_simple,
            p_h264_only,
        ];
        let ruleset = CompiledRuleset::default();

        // 1080p WEBRip HEVC must NOT match p_h264_only (id 5), and matches p_1080_web (id 1)
        let matched_1080_hevc = select_best_matching_simple_profile(
            "movie",
            &[ProfileMatchFile {
                release_name: "Dune.2021.1080p.WEBRip.DDP5.1.x265-GRP.mkv",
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
        assert_eq!(matched_1080_hevc, Some(QualityProfileId::new(1)));

        // 2160p Remux matches Simple 4K Remux (id 2), ignoring Advanced (id 3) & disabled simple (id 4)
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

        let dual_cfg = SimpleProfileConfig::for_anime_preset("dual_audio").unwrap();
        let profile = QualityProfile {
            id: QualityProfileId::new(93),
            name: "Anime Dual".to_string(),
            media_type: "anime".to_string(),
            language: "any".to_string(),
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

    #[test]
    fn unlabeled_unknown_source_releases_always_map_to_canonical_quality_tiers() {
        use crate::quality::CANONICAL_QUALITIES;

        let profile = QualityProfile {
            id: QualityProfileId::new(95),
            name: "All Canonical".to_string(),
            media_type: "movie".to_string(),
            language: "any".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "Bluray-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: default_all_tiers(true),
            format_scores: BTreeMap::new(),
            source: "custom".to_string(),
            external_id: None,
            simple_config: None,
        };
        let ruleset = CompiledRuleset::default();

        for raw in [
            "Movie.2024.2160p.x265-GRP",
            "Movie.2024.1080p.x264-GRP",
            "Movie.2024.720p.x264-GRP",
            "Movie.2024.480p.x264-GRP",
            "Movie.2024.x264-GRP",
            "[SubsPlease] Frieren - 01 (1080p) [ABC12345].mkv",
        ] {
            let eval = score_release(raw, None, None, &profile, &ruleset);
            assert!(
                CANONICAL_QUALITIES.contains(&eval.quality.as_str()),
                "release '{raw}' resolved to non-canonical quality '{}'",
                eval.quality
            );
            assert_ne!(eval.quality, "Unknown");
            assert!(
                eval.quality_rank.is_some(),
                "release '{raw}' must resolve to a ranked canonical tier"
            );
            assert!(
                eval.accepted,
                "release '{raw}' should be accepted on all-tiers profile: {:?}",
                eval.rejection_reasons
            );
        }
    }

    #[test]
    fn year_audio_channels_regional_lang_preferred_size_and_profile_language() {
        let year_cf = CustomFormat {
            id: CustomFormatId::new(401),
            name: "Modern".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "2020..2025".to_string(),
                condition_type: "year".to_string(),
                pattern: "2020..2025".to_string(),
                negate: false,
                required: true,
            }],
            source: "custom".to_string(),
            external_id: None,
        };
        let bad_year_cf = CustomFormat {
            id: CustomFormatId::new(402),
            name: "Inverted Year".to_string(),
            description: None,
            category: "other".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Bad".to_string(),
                condition_type: "year".to_string(),
                pattern: "2025..2020".to_string(),
                negate: true,
                required: true,
            }],
            source: "custom".to_string(),
            external_id: None,
        };
        let ch_cf = CustomFormat {
            id: CustomFormatId::new(403),
            name: "7.1 Audio".to_string(),
            description: None,
            category: "audio".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "7.1".to_string(),
                condition_type: "audio_channels".to_string(),
                pattern: r"^7\.1$".to_string(),
                negate: false,
                required: true,
            }],
            source: "custom".to_string(),
            external_id: None,
        };
        let ptbr_cf = CustomFormat {
            id: CustomFormatId::new(404),
            name: "PT-BR".to_string(),
            description: None,
            category: "language".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "Portuguese (Brazil)".to_string(),
                condition_type: "language".to_string(),
                pattern: "Portuguese (Brazil)".to_string(),
                negate: false,
                required: true,
            }],
            source: "custom".to_string(),
            external_id: None,
        };

        let mut tiers = default_all_tiers(true);
        for t in &mut tiers {
            if t.name == "WEBDL-1080p" {
                t.preferred_mb_per_min = Some(50.0);
            }
        }
        let scores = BTreeMap::from([
            (CustomFormatId::new(401), 100),
            (CustomFormatId::new(402), 500),
            (CustomFormatId::new(403), 75),
            (CustomFormatId::new(404), 200),
        ]);
        let profile = QualityProfile {
            id: QualityProfileId::new(400),
            name: "Track A".to_string(),
            media_type: "movie".to_string(),
            language: "Portuguese".to_string(),
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: tiers,
            format_scores: scores,
            source: "custom".to_string(),
            external_id: None,
            simple_config: None,
        };
        let rs = CompiledRuleset::from_custom_formats(&[year_cf, bad_year_cf, ch_cf, ptbr_cf]);

        let ctx = ScoreContext {
            size_bytes: Some(5_200 * 1024 * 1024),
            runtime_mins: Some(100),
            release_year: Some(2023),
            ..Default::default()
        };
        let eval = score_release_with_context(
            "Cidade.1080p.WEB-DL.PTBR.DDP7.1.x264-GRP",
            &profile,
            &rs,
            &ctx,
        );
        // 100 (year) + 75 (7.1) + 200 (PT-BR); inverted negated year fails closed (0)
        assert_eq!(eval.custom_format_score, 375);
        assert!(eval.accepted, "Portuguese base filter matches PT-BR: {:?}", eval.rejection_reasons);
        // 52 MB/min vs preferred 50 MB/min => delta 2.0 => 20 tenths
        assert_eq!(eval.preferred_size_delta_tenths, Some(20));

        let en_eval = score_release_with_context(
            "Movie.2023.1080p.WEB-DL.ENGLISH.DDP5.1.x264-GRP",
            &profile,
            &rs,
            &ctx,
        );
        assert!(!en_eval.accepted);
        assert!(
            en_eval
                .rejection_reasons
                .iter()
                .any(|r| r.contains("profile language"))
        );
    }
}
