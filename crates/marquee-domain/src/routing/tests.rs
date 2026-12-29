//! Unit tests for pure library routing evaluation, regex bounds, and collision disambiguation.
//!
//! Covers `evaluate_routing_rules`, `CompiledRoutingRuleset`, `compile_edition_regex`,
//! `profile_strict_resolutions`, `resolve_proposed_label`, and `assess_target_collision`.
//! Does *not* test DB persistence or file relocation (`marquee-core` integration tests).

use std::collections::BTreeMap;

use super::*;
use crate::enums::{
    CollisionLevel, HdrMatchMode, ImportConflictPolicy, MediaType, RoutingStage,
    VersionFolderLayout,
};
use crate::ids::{
    LibraryId, QualityProfileId, RootFolderId, RoutingRuleId, TagId, VersionTargetId,
};
use crate::quality::{QualityProfile, QualityTierConfig};

fn make_profile(allowed_tiers: &[&str]) -> QualityProfile {
    QualityProfile {
        id: QualityProfileId::new(1),
        name: "Test".to_string(),
        media_type: MediaType::Movie.as_str().to_string(),
        language: "any".to_string(),
        upgrade_allowed: true,
        cutoff_quality: allowed_tiers
            .first()
            .copied()
            .unwrap_or("WEBDL-1080p")
            .to_string(),
        cutoff_format_score: 0,
        min_format_score: 0,
        min_upgrade_increment: 1,
        qualities: allowed_tiers
            .iter()
            .map(|name| QualityTierConfig {
                name: (*name).to_string(),
                allowed: true,
                min_mb_per_min: None,
                max_mb_per_min: None,
                preferred_mb_per_min: None,
                group: None,
            })
            .collect(),
        format_scores: BTreeMap::new(),
        source: "manual".to_string(),
        external_id: None,
        simple_config: None,
    }
}

fn base_rule(id: i64, priority: i32, name: &str, lib_id: i64, rf_id: i64) -> RoutingRuleSpec {
    RoutingRuleSpec {
        id: RoutingRuleId::new(id),
        name: name.to_string(),
        priority,
        enabled: true,
        media_type: MediaType::Movie,
        target_library_id: LibraryId::new(lib_id),
        target_root_folder_id: RootFolderId::new(rf_id),
        default_label: Some(name.to_string()),
        conditions: RoutingConditions::default(),
        relocate_on_import: false,
        auto_move_on_retag: false,
        import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
        apply_to_unified_arr: false,
    }
}

fn base_ctx() -> RoutingEvalContext<'static> {
    RoutingEvalContext {
        stage: RoutingStage::Add,
        media_type: MediaType::Movie,
        tag_ids: &[],
        genre_ids: &[],
        quality_profile_id: None,
        profile_strict_resolutions: &[],
        has_file: false,
        file_resolution: None,
        file_hdr_format: None,
        content_rating: None,
        original_language: None,
        edition: None,
    }
}

#[test]
fn profile_strict_resolutions_extracts_canonical_tokens_and_rejects_unknown() {
    let uhd_only = make_profile(&["Remux-2160p", "Bluray-2160p", "WEBDL-2160p"]);
    assert_eq!(profile_strict_resolutions(&uhd_only), vec!["2160p"]);

    let mixed = make_profile(&["WEBDL-2160p", "WEBDL-1080p"]);
    assert_eq!(profile_strict_resolutions(&mixed), vec!["2160p", "1080p"]);

    let sd_tiers = make_profile(&["SD", "Telesync", "CAM"]);
    assert_eq!(profile_strict_resolutions(&sd_tiers), vec!["SD"]);

    let unknown = make_profile(&["WEBDL-2160p", "MysteryTier"]);
    assert!(profile_strict_resolutions(&unknown).is_empty());

    let empty = make_profile(&[]);
    assert!(profile_strict_resolutions(&empty).is_empty());
}

#[test]
fn evaluate_respects_priority_and_deterministic_id_tiebreak() {
    let mut r1 = base_rule(10, 20, "4K Movies", 2, 20);
    r1.conditions.resolutions = vec!["2160p".into()];

    let mut r2 = base_rule(5, 10, "Kids Movies", 3, 30);
    r2.conditions.tag_ids = vec![TagId::new(7)];

    let mut r3 = base_rule(3, 10, "Kids Priority Tiebreak", 4, 40);
    r3.conditions.tag_ids = vec![TagId::new(7)];

    let tags = [TagId::new(7)];
    let prof_res = ["2160p".to_string()];
    let ctx = RoutingEvalContext {
        tag_ids: &tags,
        profile_strict_resolutions: &prof_res,
        ..base_ctx()
    };

    let res = evaluate_routing_rules(&[r1, r2, r3], &ctx);
    assert_eq!(res.matched_rule_id, Some(RoutingRuleId::new(3)));
    assert_eq!(res.target_library_id, Some(LibraryId::new(4)));
    assert_eq!(res.trace.len(), 3);
    assert!(res.trace.iter().all(|t| t.matched));
}

#[test]
fn resolution_matching_is_strict_for_profiles_and_exact_for_files() {
    let mut rule = base_rule(1, 10, "4K Only", 2, 20);
    rule.conditions.resolutions = vec!["2160p".into()];

    let mixed = ["2160p".to_string(), "1080p".to_string()];
    let add_ctx = RoutingEvalContext {
        stage: RoutingStage::Add,
        profile_strict_resolutions: &mixed,
        ..base_ctx()
    };
    let add_res = evaluate_routing_rules(std::slice::from_ref(&rule), &add_ctx);
    assert_eq!(add_res.matched_rule_id, None);
    assert_eq!(add_res.trace[0].failed_conditions, vec!["resolutions"]);

    let import_ctx = RoutingEvalContext {
        stage: RoutingStage::Import,
        profile_strict_resolutions: &mixed,
        has_file: true,
        file_resolution: Some("2160p"),
        ..base_ctx()
    };
    let import_res = evaluate_routing_rules(&[rule], &import_ctx);
    assert_eq!(import_res.matched_rule_id, Some(RoutingRuleId::new(1)));
}

#[test]
fn hdr_mode_and_formats_require_file_and_handle_composite_hdr_strings() {
    let mut hdr_rule = base_rule(1, 10, "4K DV", 2, 20);
    hdr_rule.conditions.hdr_mode = HdrMatchMode::HdrOnly;
    hdr_rule.conditions.hdr_formats = vec!["DV".into()];

    let mut sdr_rule = base_rule(2, 20, "SDR", 3, 30);
    sdr_rule.conditions.hdr_mode = HdrMatchMode::SdrOnly;

    let no_file = evaluate_routing_rules(&[hdr_rule.clone(), sdr_rule.clone()], &base_ctx());
    assert_eq!(no_file.matched_rule_id, None);

    let dv_ctx = RoutingEvalContext {
        stage: RoutingStage::Import,
        has_file: true,
        file_resolution: Some("2160p"),
        file_hdr_format: Some("DV HDR10+"),
        ..base_ctx()
    };
    let dv_res = evaluate_routing_rules(&[hdr_rule.clone(), sdr_rule.clone()], &dv_ctx);
    assert_eq!(dv_res.matched_rule_id, Some(RoutingRuleId::new(1)));

    let sdr_ctx = RoutingEvalContext {
        stage: RoutingStage::Import,
        has_file: true,
        file_resolution: Some("1080p"),
        file_hdr_format: None,
        ..base_ctx()
    };
    let sdr_res = evaluate_routing_rules(&[hdr_rule, sdr_rule], &sdr_ctx);
    assert_eq!(sdr_res.matched_rule_id, Some(RoutingRuleId::new(2)));
}

#[test]
fn hdr_token_matches_any_non_sdr_hdr_format_consistently() {
    let mut rule = base_rule(1, 10, "Any HDR", 2, 20);
    rule.conditions.hdr_formats = vec!["HDR".into()];

    let pq_ctx = RoutingEvalContext {
        has_file: true,
        file_hdr_format: Some("PQ"),
        ..base_ctx()
    };
    assert_eq!(
        evaluate_routing_rules(std::slice::from_ref(&rule), &pq_ctx).matched_rule_id,
        Some(RoutingRuleId::new(1))
    );

    let sdr_ctx = RoutingEvalContext {
        has_file: true,
        file_hdr_format: Some("SDR"),
        ..base_ctx()
    };
    assert_eq!(
        evaluate_routing_rules(&[rule], &sdr_ctx).matched_rule_id,
        None
    );
}

#[test]
fn edition_regex_matches_case_insensitively_and_rejects_oversized_or_control_patterns() {
    let mut rule = base_rule(1, 10, "IMAX", 2, 20);
    rule.conditions.edition_regex = Some("imax|director'?s\\s+cut".into());

    let ctx = RoutingEvalContext {
        edition: Some("Director's Cut"),
        ..base_ctx()
    };
    let res = evaluate_routing_rules(std::slice::from_ref(&rule), &ctx);
    assert_eq!(res.matched_rule_id, Some(RoutingRuleId::new(1)));

    let too_long = "a".repeat(EDITION_REGEX_MAX_LEN + 1);
    assert!(compile_edition_regex(&too_long).is_err());
    assert!(compile_edition_regex("imax\n").is_err());
    assert!(compile_edition_regex("imax\0cut").is_err());
    assert!(compile_edition_regex("a{1000}{1000}").is_err());
}

#[test]
fn disabled_and_wrong_media_type_rules_are_traced_as_skipped() {
    let mut disabled = base_rule(1, 10, "Disabled", 2, 20);
    disabled.enabled = false;

    let mut series_rule = base_rule(2, 20, "Series Rule", 3, 30);
    series_rule.media_type = MediaType::Series;

    let res = evaluate_routing_rules(&[disabled, series_rule], &base_ctx());
    assert_eq!(res.matched_rule_id, None);
    assert_eq!(res.trace[0].skipped_reason.as_deref(), Some("disabled"));
    assert_eq!(
        res.trace[1].skipped_reason.as_deref(),
        Some("media_type_mismatch")
    );
}

#[test]
fn collision_assessment_respects_shared_vs_separate_folder_layout() {
    let sibling = SiblingTargetInfo {
        version_target_id: VersionTargetId::new(100),
        root_folder_id: RootFolderId::new(10),
        folder_path: "Inception (2010)".to_string(),
        label: "4K HDR".to_string(),
        edition: None,
    };

    let shared_distinct = assess_target_collision(
        std::slice::from_ref(&sibling),
        None,
        RootFolderId::new(10),
        None,
        "Inception (2010)",
        "4K SDR",
        None,
        VersionFolderLayout::SharedFolder,
    );
    assert_eq!(shared_distinct.level, CollisionLevel::LibrarySibling);
    assert_eq!(shared_distinct.suggested_label, None);
    assert_eq!(shared_distinct.suggested_folder_path, None);

    let shared_dup = assess_target_collision(
        std::slice::from_ref(&sibling),
        None,
        RootFolderId::new(10),
        None,
        "Inception (2010)",
        "4K HDR",
        None,
        VersionFolderLayout::SharedFolder,
    );
    assert_eq!(shared_dup.level, CollisionLevel::PathOrLabelCollision);
    assert_eq!(shared_dup.suggested_label.as_deref(), Some("4K HDR (2)"));
    assert_eq!(shared_dup.suggested_folder_path, None);

    let separate_same_dir = assess_target_collision(
        std::slice::from_ref(&sibling),
        None,
        RootFolderId::new(10),
        None,
        "Inception (2010)",
        "4K SDR",
        None,
        VersionFolderLayout::SeparateFolders,
    );
    assert_eq!(
        separate_same_dir.level,
        CollisionLevel::PathOrLabelCollision
    );
    assert_eq!(
        separate_same_dir.suggested_folder_path.as_deref(),
        Some("Inception (2010) [4K SDR]")
    );

    let self_only = assess_target_collision(
        &[sibling],
        Some(VersionTargetId::new(100)),
        RootFolderId::new(10),
        None,
        "Inception (2010)",
        "4K HDR",
        None,
        VersionFolderLayout::SeparateFolders,
    );
    assert_eq!(self_only.level, CollisionLevel::None);
}

#[test]
fn collision_disambiguation_inserts_suffix_before_standalone_video_extension() {
    let sibling = SiblingTargetInfo {
        version_target_id: VersionTargetId::new(200),
        root_folder_id: RootFolderId::new(10),
        folder_path: "Inception (2010).mkv".to_string(),
        label: "4K HDR".to_string(),
        edition: None,
    };

    let res = assess_target_collision(
        &[sibling],
        None,
        RootFolderId::new(10),
        None,
        "Inception (2010).mkv",
        "4K SDR",
        None,
        VersionFolderLayout::SeparateFolders,
    );
    assert_eq!(res.level, CollisionLevel::PathOrLabelCollision);
    assert_eq!(
        res.suggested_folder_path.as_deref(),
        Some("Inception (2010) [4K SDR].mkv")
    );
}

#[test]
fn empty_conditions_rule_fails_closed_and_compiled_ruleset_matches_evaluator() {
    let empty_rule = base_rule(1, 10, "Orphaned Rule", 2, 20);
    assert!(empty_rule.conditions.is_empty());

    let direct = evaluate_routing_rules(std::slice::from_ref(&empty_rule), &base_ctx());
    assert_eq!(direct.matched_rule_id, None);
    assert_eq!(
        direct.trace[0].skipped_reason.as_deref(),
        Some("empty_conditions")
    );

    let compiled = CompiledRoutingRuleset::compile(vec![empty_rule]);
    let compiled_res = compiled.evaluate(&base_ctx());
    assert_eq!(compiled_res.matched_rule_id, None);
    assert_eq!(
        compiled_res.trace[0].skipped_reason.as_deref(),
        Some("empty_conditions")
    );
}

#[test]
fn routing_handles_sdr_format_blank_file_attrs_interlaced_res_and_language_codes() {
    let mut sdr_fmt_rule = base_rule(1, 10, "SDR Format", 2, 20);
    sdr_fmt_rule.conditions.hdr_formats = vec!["SDR".into()];

    let mut lang_res_rule = base_rule(2, 20, "Anime 1080", 3, 30);
    lang_res_rule.conditions.original_languages = vec!["Japanese".into()];
    lang_res_rule.conditions.resolutions = vec!["1080p".into()];

    let blank_ctx = RoutingEvalContext {
        has_file: false,
        file_resolution: Some("   "),
        file_hdr_format: Some(""),
        ..base_ctx()
    };
    let blank_res = evaluate_routing_rules(std::slice::from_ref(&sdr_fmt_rule), &blank_ctx);
    assert_eq!(blank_res.matched_rule_id, None);

    let sdr_ctx = RoutingEvalContext {
        has_file: true,
        file_resolution: Some("1080p"),
        file_hdr_format: None,
        ..base_ctx()
    };
    let sdr_res = evaluate_routing_rules(std::slice::from_ref(&sdr_fmt_rule), &sdr_ctx);
    assert_eq!(sdr_res.matched_rule_id, Some(RoutingRuleId::new(1)));

    let interlaced_ctx = RoutingEvalContext {
        has_file: true,
        file_resolution: Some("1080i"),
        original_language: Some("ja"),
        ..base_ctx()
    };
    let compiled = CompiledRoutingRuleset::compile(vec![lang_res_rule]);
    let lang_res = compiled.evaluate(&interlaced_ctx);
    assert_eq!(lang_res.matched_rule_id, Some(RoutingRuleId::new(2)));
}

#[test]
fn collision_assessment_suggests_labels_for_default_shared_and_empty_with_edition() {
    let named_sibling = SiblingTargetInfo {
        version_target_id: VersionTargetId::new(100),
        root_folder_id: RootFolderId::new(10),
        folder_path: "Inception (2010)".to_string(),
        label: "4K".to_string(),
        edition: None,
    };
    let res_default = assess_target_collision(
        std::slice::from_ref(&named_sibling),
        None,
        RootFolderId::new(10),
        None,
        "Inception (2010)",
        "Default",
        None,
        VersionFolderLayout::SharedFolder,
    );
    assert_eq!(res_default.level, CollisionLevel::PathOrLabelCollision);
    assert_eq!(res_default.suggested_label.as_deref(), Some("Default (2)"));

    let default_sibling = SiblingTargetInfo {
        version_target_id: VersionTargetId::new(101),
        root_folder_id: RootFolderId::new(10),
        folder_path: "Inception (2010)".to_string(),
        label: "Default".to_string(),
        edition: None,
    };
    let res_empty_ed = assess_target_collision(
        std::slice::from_ref(&default_sibling),
        None,
        RootFolderId::new(10),
        None,
        "Inception (2010)",
        "",
        Some("IMAX"),
        VersionFolderLayout::SharedFolder,
    );
    assert_eq!(res_empty_ed.level, CollisionLevel::PathOrLabelCollision);
    assert_eq!(res_empty_ed.suggested_label.as_deref(), Some("IMAX"));
}

#[test]
fn resolve_proposed_label_honors_precedence_and_explicit_override() {
    assert_eq!(
        resolve_proposed_label(Some("4K"), Some("UHD"), Some("Default"), false),
        "4K"
    );
    assert_eq!(
        resolve_proposed_label(Some("4K"), Some("UHD"), Some("Custom"), true),
        "Custom"
    );
    assert_eq!(
        resolve_proposed_label(Some("4K"), Some("UHD"), Some("Default"), true),
        "4K"
    );
    assert_eq!(
        resolve_proposed_label(None, Some("UHD"), Some("Default"), false),
        "UHD"
    );
    assert_eq!(resolve_proposed_label(None, None, None, false), "Default");
}

#[test]
fn assess_target_collision_clamps_suggested_label_to_64_chars() {
    let long_label = "A".repeat(50);
    let long_edition = "B".repeat(40);
    let sibling = SiblingTargetInfo {
        version_target_id: VersionTargetId::new(1),
        root_folder_id: RootFolderId::new(1),
        folder_path: "Film (2024)".to_string(),
        label: long_label.clone(),
        edition: None,
    };
    let res = assess_target_collision(
        &[sibling],
        None,
        RootFolderId::new(1),
        None,
        "Film (2024)",
        &long_label,
        Some(&long_edition),
        VersionFolderLayout::SharedFolder,
    );
    let suggested = res.suggested_label.expect("expected suggested_label");
    assert!(
        suggested.chars().count() <= 64,
        "suggested label must fit VARCHAR(64), got {} chars: {suggested}",
        suggested.chars().count()
    );
    assert_ne!(suggested, long_label);
}

#[test]
fn collision_detects_mixed_abs_rel_and_dot_segments_with_root() {
    let sib = SiblingTargetInfo {
        version_target_id: VersionTargetId::new(10),
        root_folder_id: RootFolderId::new(5),
        folder_path: "/media/movies-4k/Dune (2021)".to_string(),
        label: "4K".to_string(),
        edition: None,
    };
    let res = assess_target_collision(
        &[sib],
        None,
        RootFolderId::new(5),
        Some("/media/movies-4k"),
        "./Dune (2021)",
        "4K HDR",
        None,
        VersionFolderLayout::SeparateFolders,
    );
    assert_eq!(res.level, CollisionLevel::PathOrLabelCollision);
    assert!(res.suggested_folder_path.is_some());
}

#[test]
fn resolve_label_and_suggested_folder_and_edition_parens_respect_bounds() {
    let long_lib = "L".repeat(100);
    let resolved = resolve_proposed_label(None, Some(&long_lib), Some("Default"), false);
    assert_eq!(resolved.chars().count(), 64);

    let long_folder = format!("{}.mkv", "F".repeat(505));
    let sib = SiblingTargetInfo {
        version_target_id: VersionTargetId::new(1),
        root_folder_id: RootFolderId::new(2),
        folder_path: long_folder.clone(),
        label: "4K".to_string(),
        edition: None,
    };
    let res_folder = assess_target_collision(
        &[sib],
        None,
        RootFolderId::new(2),
        None,
        &long_folder,
        "UHD",
        None,
        VersionFolderLayout::SeparateFolders,
    );
    let sf = res_folder.suggested_folder_path.expect("suggested folder");
    assert!(sf.chars().count() <= 512, "got {} chars", sf.chars().count());
    assert!(sf.ends_with(".mkv"), "extension must be preserved: {sf}");

    let long_ed = "E".repeat(80);
    let sib_lbl = SiblingTargetInfo {
        version_target_id: VersionTargetId::new(3),
        root_folder_id: RootFolderId::new(2),
        folder_path: "Film (2024)".to_string(),
        label: "4K".to_string(),
        edition: None,
    };
    let res_ed = assess_target_collision(
        &[sib_lbl],
        None,
        RootFolderId::new(2),
        None,
        "Film (2024)",
        "4K",
        Some(&long_ed),
        VersionFolderLayout::SharedFolder,
    );
    let sl = res_ed.suggested_label.expect("suggested label");
    assert!(sl.chars().count() <= 64);
    assert!(sl.starts_with('(') && sl.ends_with(')'), "unbalanced parens: {sl}");
}

#[test]
fn original_language_rule_matches_regional_subtags_without_cross_region_false_positive() {
    let mut pt_rule = base_rule(1, 10, "Portuguese", 2, 20);
    pt_rule.conditions.original_languages = vec!["pt".into()];
    let mut pt_pt_rule = base_rule(2, 20, "PT-PT Only", 3, 30);
    pt_pt_rule.conditions.original_languages = vec!["pt-PT".into()];

    let br_ctx = RoutingEvalContext {
        original_language: Some("pt-BR"),
        ..base_ctx()
    };
    assert_eq!(
        evaluate_routing_rules(std::slice::from_ref(&pt_rule), &br_ctx).matched_rule_id,
        Some(RoutingRuleId::new(1))
    );
    assert_eq!(
        evaluate_routing_rules(std::slice::from_ref(&pt_pt_rule), &br_ctx).matched_rule_id,
        None
    );
}
