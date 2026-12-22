//! Property-based tests for untrusted release parsing, filename sanitization, and byte truncation.
//!
//! Verifies that `marquee-domain` parsers never panic on arbitrary UTF-8 inputs and that
//! filesystem naming sanitizers enforce strict path-traversal and byte-length invariants.

use marquee_domain::naming::{MediaManagementConfig, sanitize_segment, truncate_filename_bytes};
use marquee_domain::parser::{
    extract_bare_episode_number, extract_season_from_folder, is_anime_extra_filename,
    parse_release_name,
};
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn parse_release_name_never_panics_on_arbitrary_utf8(input in ".*") {
        let _ = parse_release_name(&input);
        let _ = extract_season_from_folder(&input);
        let _ = extract_bare_episode_number(&input);
        let _ = is_anime_extra_filename(&input);
    }

    #[test]
    fn sanitize_segment_never_emits_path_separators_nuls_or_traversal(input in ".*") {
        let cfg = MediaManagementConfig::default();
        let out = sanitize_segment(&input, &cfg);
        prop_assert!(!out.contains('/'), "sanitized segment contained '/': {out:?}");
        prop_assert!(!out.contains('\\'), "sanitized segment contained '\\': {out:?}");
        prop_assert!(!out.contains('\0'), "sanitized segment contained NUL: {out:?}");
        prop_assert_ne!(out.as_str(), ".");
        prop_assert_ne!(out.as_str(), "..");
    }

    #[test]
    fn truncate_filename_bytes_respects_byte_budget_and_utf8(
        stem in ".{0,300}",
        ext in prop::option::of("[a-zA-Z0-9]{1,6}"),
        max_bytes in 16usize..256usize,
    ) {
        let fname = match ext {
            Some(e) => format!("{stem}.{e}"),
            None => stem,
        };
        let truncated = truncate_filename_bytes(&fname, max_bytes);
        prop_assert!(
            truncated.len() <= max_bytes,
            "truncated len {} exceeded max_bytes {} for input {:?}",
            truncated.len(),
            max_bytes,
            fname
        );
    }
}
