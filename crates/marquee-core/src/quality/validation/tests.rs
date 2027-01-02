//! Unit and regression tests for `quality::validation`.
//!
//! Covers Simple-mode profile normalization, contiguous group checks, cutoff resolution,
//! regex-literal flag/byte caps, control-char tier sanitization, and `IndexerFlag` validation.

use std::collections::BTreeMap;

use marquee_domain::quality::{FormatCondition, QualityTierConfig, SimpleProfileConfig};
use marquee_domain::{ProfileMode, VirtualMediaType};

use super::super::types::{SaveCustomFormatInput, SaveQualityProfileInput, SaveReleaseProfileInput};
use super::*;

fn tier(name: &str, allowed: bool, group: Option<&str>) -> QualityTierConfig {
    QualityTierConfig {
        name: name.to_string(),
        allowed,
        min_mb_per_min: None,
        max_mb_per_min: None,
        preferred_mb_per_min: None,
        group: group.map(str::to_string),
    }
}

#[test]
fn simple_profile_preserves_per_tier_toggles_and_normalizes_group_chips() {
    let input = SaveQualityProfileInput {
        default_label: None,
        name: "WEBDL Only".to_string(),
        media_type: VirtualMediaType::Movie,
        language: "any".to_string(),
        mode: ProfileMode::Simple,
        upgrade_allowed: true,
        cutoff_quality: "WEBDL-1080p".to_string(),
        min_format_score: 0,
        cutoff_format_score: 0,
        min_upgrade_increment: 1,
        qualities: vec![
            tier("WEBDL-1080p", true, Some("WEB 1080p")),
            tier("WEBRip-1080p", false, Some("WEB 1080p")),
        ],
        format_scores: BTreeMap::new(),
        simple_config: Some(SimpleProfileConfig {
            prefer_groups: vec![
                "  FLUX ".to_string(),
                "flux".to_string(),
                "".to_string(),
                "NTb".to_string(),
            ],
            avoid_groups: vec![" YTS ".to_string(), "yts".to_string()],
            anime_preset: Some("   ".to_string()),
            ..SimpleProfileConfig::default()
        }),
    };

    let clean = validate_profile_input(input).unwrap();
    assert!(clean.qualities[0].allowed);
    assert!(
        !clean.qualities[1].allowed,
        "validation must preserve user-unchecked WEBRip-1080p"
    );
    let cfg = clean.simple_config.unwrap();
    assert_eq!(cfg.prefer_groups, vec!["FLUX", "NTb"]);
    assert_eq!(cfg.avoid_groups, vec!["YTS"]);
    assert_eq!(cfg.anime_preset, None);
}

#[test]
fn simple_profile_repairs_stale_hdtv_720p_group_and_out_of_order_tiers_while_preserving_allowed() {
    // Legacy pre-Wave-3 Movie Simple profile: HDTV-720p carried stale group "720p HD"
    // (separated by HDTV-1080p) and WEBRip-720p was appended at the end.
    let input = SaveQualityProfileInput {
        default_label: None,
        name: "Legacy Movie Simple".to_string(),
        media_type: VirtualMediaType::Movie,
        language: "any".to_string(),
        mode: ProfileMode::Simple,
        upgrade_allowed: true,
        cutoff_quality: "WEBDL-1080p".to_string(),
        min_format_score: 0,
        cutoff_format_score: 0,
        min_upgrade_increment: 1,
        qualities: vec![
            tier("WEBDL-1080p", true, Some("WEB 1080p")),
            tier("WEBRip-1080p", false, Some("WEB 1080p")),
            tier("Bluray-720p", true, Some("720p HD")),
            tier("WEBDL-720p", true, Some("720p HD")),
            tier("HDTV-1080p", false, None),
            tier("HDTV-720p", false, Some("720p HD")),
            tier("SD", false, None),
            tier("WEBRip-720p", false, Some("720p HD")),
        ],
        format_scores: BTreeMap::new(),
        simple_config: Some(SimpleProfileConfig::default()),
    };

    let clean = validate_profile_input(input).unwrap();
    let hdtv_720 = clean
        .qualities
        .iter()
        .find(|q| q.name == "HDTV-720p")
        .unwrap();
    assert_eq!(hdtv_720.group, None);
    let webrip_1080 = clean
        .qualities
        .iter()
        .find(|q| q.name == "WEBRip-1080p")
        .unwrap();
    assert!(!webrip_1080.allowed);
    let webrip_720 = clean
        .qualities
        .iter()
        .find(|q| q.name == "WEBRip-720p")
        .unwrap();
    assert!(!webrip_720.allowed);
    assert_eq!(webrip_720.group.as_deref(), Some("720p HD"));
}

#[test]
fn rejects_non_contiguous_quality_groups() {
    let input = SaveQualityProfileInput {
        default_label: None,
        name: "Split Group".to_string(),
        media_type: VirtualMediaType::Movie,
        language: "any".to_string(),
        mode: ProfileMode::Advanced,
        upgrade_allowed: true,
        cutoff_quality: "Bluray-2160p".to_string(),
        min_format_score: 0,
        cutoff_format_score: 0,
        min_upgrade_increment: 1,
        qualities: vec![
            tier("Bluray-2160p", true, Some("Disc")),
            tier("WEBDL-2160p", true, None),
            tier("Bluray-1080p", true, Some("Disc")),
        ],
        format_scores: BTreeMap::new(),
        simple_config: None,
    };
    assert!(validate_profile_input(input).is_err());
}

#[test]
fn simple_profile_snaps_disallowed_cutoff_and_advanced_rejects_it() {
    let simple_input = SaveQualityProfileInput {
        default_label: None,
        name: "1080p WEB Only".to_string(),
        media_type: VirtualMediaType::Movie,
        language: "any".to_string(),
        mode: ProfileMode::Simple,
        upgrade_allowed: true,
        cutoff_quality: "Bluray-1080p".to_string(),
        min_format_score: 0,
        cutoff_format_score: 0,
        min_upgrade_increment: 1,
        qualities: vec![
            tier("Bluray-1080p", false, Some("Bluray 1080p")),
            tier("WEBDL-1080p", true, Some("WEB 1080p")),
            tier("WEBRip-1080p", true, Some("WEB 1080p")),
        ],
        format_scores: BTreeMap::new(),
        simple_config: Some(SimpleProfileConfig::default()),
    };
    let clean = validate_profile_input(simple_input).unwrap();
    assert_eq!(clean.cutoff_quality, "WEBDL-1080p");

    let adv_input = SaveQualityProfileInput {
        default_label: None,
        name: "Advanced Bad Cutoff".to_string(),
        media_type: VirtualMediaType::Movie,
        language: "any".to_string(),
        mode: ProfileMode::Advanced,
        upgrade_allowed: true,
        cutoff_quality: "Bluray-1080p".to_string(),
        min_format_score: 0,
        cutoff_format_score: 0,
        min_upgrade_increment: 1,
        qualities: vec![
            tier("Bluray-1080p", false, None),
            tier("WEBDL-1080p", true, None),
        ],
        format_scores: BTreeMap::new(),
        simple_config: None,
    };
    assert!(validate_profile_input(adv_input).is_err());
}

#[test]
fn validate_profile_normalizes_and_bounds_default_label() {
    let base = |label: Option<&str>| SaveQualityProfileInput {
        default_label: label.map(str::to_string),
        name: "Label Check".to_string(),
        media_type: VirtualMediaType::Movie,
        language: "any".to_string(),
        mode: ProfileMode::Advanced,
        upgrade_allowed: true,
        cutoff_quality: "WEBDL-1080p".to_string(),
        min_format_score: 0,
        cutoff_format_score: 0,
        min_upgrade_increment: 1,
        qualities: vec![tier("WEBDL-1080p", true, None)],
        format_scores: BTreeMap::new(),
        simple_config: None,
    };

    assert_eq!(validate_profile_input(base(Some("  4K HDR  "))).unwrap().default_label.as_deref(), Some("4K HDR"));
    assert_eq!(validate_profile_input(base(Some("   "))).unwrap().default_label, None);
    assert_eq!(validate_profile_input(base(None)).unwrap().default_label, None);
    assert!(validate_profile_input(base(Some("bad\nlabel"))).is_err());
    let too_long = "x".repeat(65);
    assert!(validate_profile_input(base(Some(&too_long))).is_err());
}

#[test]
fn release_profile_rejects_oversized_regex_literal_and_flags() {
    assert!(marquee_domain::quality::release_profiles::parse_regex_literal("/abc/iiiiiiiii").is_none());
    assert!(marquee_domain::quality::release_profiles::parse_regex_literal("/abc/ii").is_none());
    assert!(marquee_domain::quality::release_profiles::parse_regex_literal("/abc/im").is_some());

    let huge = format!("/{}/i", "a".repeat(5_000));
    let oversized = SaveReleaseProfileInput {
        name: "RP".to_string(),
        enabled: true,
        media_type: marquee_domain::RuleMediaScope::Any,
        indexer_id: None,
        required: vec![huge],
        ignored: vec![],
        tag_ids: vec![],
    };
    assert!(validate_release_profile_input(oversized).is_err());
}

#[test]
fn sanitize_tiers_strips_control_chars_from_name_and_group() {
    let cleaned = sanitize_tiers(vec![
        tier("WEB\nDL-1080p\x07", true, Some("WEB\t1080p\r")),
        tier("\x00\x01", true, None),
    ]);
    assert_eq!(cleaned.len(), 1);
    assert_eq!(cleaned[0].name, "WEBDL-1080p");
    assert_eq!(cleaned[0].group.as_deref(), Some("WEB1080p"));
}

#[test]
fn custom_format_rejects_empty_canonical_indexer_flag() {
    let input = SaveCustomFormatInput {
        name: "Empty Flag".to_string(),
        description: None,
        include_when_renaming: false,
        conditions: vec![FormatCondition {
            name: "Flag".to_string(),
            condition_type: "indexer_flag".to_string(),
            pattern: "g_".to_string(),
            negate: false,
            required: true,
        }],
    };
    assert!(validate_custom_format_input(input).is_err());
}
