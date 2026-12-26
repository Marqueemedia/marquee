//! Strict version-target language, edition, and search-term matching against parsed releases.
//!
//! Owns `SUPPORTED_TARGET_LANGUAGES`, `normalize_target_language`, `release_matches_target_language`,
//! `release_matches_target_edition`, and `build_target_search_terms`. Does *not* own raw token
//! parsing (`metadata.rs`) or quality-profile scoring (`quality/scorer.rs`).
//! Invariants: rejects bare `MULTI` for non-English targets and rejects subtitle-only `SUBFRENCH`/`VOSTFR` for French audio.

use super::types::tokenize_alnum;
use super::{ParsedRelease, metadata_start_offset};

/// Canonical audio languages supported for version-target language targeting.
pub const SUPPORTED_TARGET_LANGUAGES: &[&str] = &[
    "English",
    "French",
    "Spanish",
    "Spanish (Latino)",
    "German",
    "Italian",
    "Japanese",
    "Korean",
    "Chinese",
    "Portuguese",
    "Portuguese (Brazil)",
    "Russian",
    "Dutch",
    "Flemish",
    "Polish",
    "Swedish",
    "Norwegian",
    "Danish",
    "Finnish",
    "Hindi",
    "Arabic",
    "Turkish",
    "Czech",
    "Hungarian",
    "Greek",
    "Hebrew",
    "Thai",
    "Vietnamese",
    "Ukrainian",
];

/// Normalize a user-supplied language name or ISO-639 code to a canonical Marquee language label.
pub fn normalize_target_language(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "en" | "eng" | "english" => Some("English"),
        "fr" | "fra" | "fre" | "french" | "truefrench" | "vff" | "vfq" | "vfi" | "vf2" => {
            Some("French")
        }
        "es" | "spa" | "esp" | "spanish" | "espanol" | "castellano" => Some("Spanish"),
        "es-419" | "es-la" | "es_la" | "es-mx" | "spanish (latino)" | "latino" => {
            Some("Spanish (Latino)")
        }
        "de" | "deu" | "ger" | "german" | "deutsch" => Some("German"),
        "it" | "ita" | "italian" | "italiano" => Some("Italian"),
        "ja" | "jpn" | "jap" | "japanese" => Some("Japanese"),
        "ko" | "kor" | "korean" => Some("Korean"),
        "zh" | "zho" | "chi" | "chinese" | "mandarin" | "cantonese" => Some("Chinese"),
        "pt" | "por" | "portuguese" => Some("Portuguese"),
        "pt-br" | "pt_br" | "ptbr" | "portuguese (brazil)" | "brazilian" => {
            Some("Portuguese (Brazil)")
        }
        "ru" | "rus" | "russian" => Some("Russian"),
        "nl" | "nld" | "dut" | "dutch" => Some("Dutch"),
        "vls" | "nl-be" | "nl_be" | "flemish" => Some("Flemish"),
        "pl" | "pol" | "polish" => Some("Polish"),
        "sv" | "swe" | "swedish" => Some("Swedish"),
        "no" | "nor" | "nb" | "nn" | "norwegian" => Some("Norwegian"),
        "da" | "dan" | "danish" => Some("Danish"),
        "fi" | "fin" | "finnish" => Some("Finnish"),
        "hi" | "hin" | "hindi" => Some("Hindi"),
        "ar" | "ara" | "arabic" => Some("Arabic"),
        "tr" | "tur" | "turkish" => Some("Turkish"),
        "cs" | "ces" | "cze" | "czech" => Some("Czech"),
        "hu" | "hun" | "hungarian" => Some("Hungarian"),
        "el" | "ell" | "gre" | "greek" => Some("Greek"),
        "he" | "heb" | "hebrew" => Some("Hebrew"),
        "th" | "tha" | "thai" => Some("Thai"),
        "vi" | "vie" | "vietnamese" => Some("Vietnamese"),
        "uk" | "ukr" | "ukrainian" => Some("Ukrainian"),
        _ => crate::quality::conditions::normalize_language_code_or_name(raw),
    }
}

/// Strict check whether a candidate release matches a version target's `preferred_language`.
///
/// - Bare `MULTI` (without the target language explicitly spelled out, e.g. `MULTI.VFF` or
///   `MULTI.FRENCH`) is **rejected** for non-English targets.
/// - Subtitle-only markers (e.g. `SUBFRENCH`, `VOSTFR`) do **not** satisfy a `French` audio target
///   unless an explicit French audio marker (`FRENCH`, `TRUEFRENCH`, `VFF`, `VFQ`, `VFI`, `VF2`,
///   `FRA`, `FRE`) is also present.
pub fn release_matches_target_language(
    raw_title: &str,
    parsed: &ParsedRelease,
    target_language: &str,
) -> bool {
    let trimmed = target_language.trim();
    if trimmed.is_empty() {
        return true;
    }
    let canonical = normalize_target_language(trimmed).unwrap_or(trimmed);

    if canonical.eq_ignore_ascii_case("English") {
        return parsed.dual_audio
            || parsed
                .languages
                .iter()
                .any(|l| l.eq_ignore_ascii_case("English") || l.eq_ignore_ascii_case("Multi"));
    }

    if !parsed
        .languages
        .iter()
        .any(|l| crate::quality::conditions::language_token_matches(l, canonical))
    {
        return false;
    }

    // Guard French audio targets against subtitle-only releases (`SUBFRENCH` / `VOSTFR`).
    if canonical.eq_ignore_ascii_case("French") {
        let meta_start = metadata_start_offset(raw_title);
        let meta_upper = raw_title
            .get(meta_start..)
            .unwrap_or(raw_title)
            .to_ascii_uppercase();
        let tokens = tokenize_alnum(&meta_upper);
        let has_explicit_french_audio = tokens.iter().any(|t| {
            matches!(
                t.text,
                "FRENCH"
                    | "TRUEFRENCH"
                    | "VFF"
                    | "VFQ"
                    | "VFI"
                    | "VFB"
                    | "VF2"
                    | "FRA"
                    | "FRE"
            )
        });
        if !has_explicit_french_audio {
            return false;
        }
    }

    true
}

fn edition_tokens(raw: &str) -> Vec<String> {
    raw.replace(['\'', '’', '`'], "")
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect()
}

fn canonical_edition_family(tokens: &[String]) -> Option<&'static str> {
    let refs: Vec<&str> = tokens.iter().map(String::as_str).collect();
    match refs.as_slice() {
        ["directors", "cut"] | ["director", "cut"] | ["dc"] => Some("directors_cut"),
        ["extended"] | ["extended", "cut"] | ["extended", "edition"] => Some("extended"),
        ["imax", "enhanced"] => Some("imax_enhanced"),
        ["imax"] => Some("imax"),
        ["theatrical"] | ["theatrical", "cut"] | ["theatrical", "edition"] => Some("theatrical"),
        ["unrated"] | ["unrated", "cut"] | ["unrated", "edition"] => Some("unrated"),
        ["uncut"] | ["uncut", "edition"] => Some("uncut"),
        ["final", "cut"] => Some("final_cut"),
        ["ultimate"] | ["ultimate", "cut"] | ["ultimate", "edition"] => Some("ultimate"),
        ["special", "edition"] => Some("special_edition"),
        ["collectors", "edition"] | ["collector", "edition"] => Some("collectors_edition"),
        ["anniversary", "edition"] => Some("anniversary_edition"),
        ["criterion"] | ["criterion", "collection"] | ["criterion", "edition"] => Some("criterion"),
        ["open", "matte"] => Some("open_matte"),
        ["remastered"] | ["remaster"] => Some("remastered"),
        ["rogue", "cut"] => Some("rogue_cut"),
        ["assembly", "cut"] => Some("assembly_cut"),
        ["redux"] => Some("redux"),
        ["hybrid"] => Some("hybrid"),
        _ => None,
    }
}

fn has_contiguous_tokens(haystack: &[String], needle: &[String]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|win| win.iter().zip(needle.iter()).all(|(a, b)| a == b))
}

/// Strict check whether a candidate release matches a version target's `edition`.
///
/// Rejects releases without a matching edition (e.g. standard theatrical releases are rejected
/// when the target specifies `"Director's Cut"` or `"Extended"`).
pub fn release_matches_target_edition(
    raw_title: &str,
    parsed: &ParsedRelease,
    target_edition: &str,
) -> bool {
    let target_tokens = edition_tokens(target_edition);
    if target_tokens.is_empty() {
        return true;
    }
    let target_family = canonical_edition_family(&target_tokens);

    if let Some(ref parsed_ed) = parsed.edition {
        let parsed_tokens = edition_tokens(parsed_ed);
        if parsed_tokens == target_tokens {
            return true;
        }
        let parsed_family = canonical_edition_family(&parsed_tokens);
        if let (Some(tf), Some(pf)) = (target_family, parsed_family) {
            if tf == pf {
                return true;
            }
            // Requesting "IMAX" also accepts "IMAX Enhanced"; requesting "IMAX Enhanced" stays strict.
            if tf == "imax" && pf == "imax_enhanced" {
                return true;
            }
        }
        if has_contiguous_tokens(&parsed_tokens, &target_tokens) {
            return true;
        }
    }

    // Inspect the release's metadata region (excluding any trailing `-GROUP` like `-DC`).
    let meta_start = metadata_start_offset(raw_title);
    let stem = super::types::strip_known_extension(raw_title);
    let stem_offset = stem.as_ptr() as usize - raw_title.as_ptr() as usize;
    let rel_meta_start = meta_start.saturating_sub(stem_offset).min(stem.len());
    let upper = stem.to_ascii_uppercase();
    let tok_spans = tokenize_alnum(&upper);
    let first_tech_idx = super::metadata::find_first_technical_token(&upper);
    let (_, trailing_group_start) =
        super::release_group::extract_release_group_with_span(stem, &tok_spans, first_tech_idx);
    let rel_meta_end = trailing_group_start
        .unwrap_or(stem.len())
        .max(rel_meta_start);
    let meta_slice = stem.get(rel_meta_start..rel_meta_end).unwrap_or("");
    if meta_slice.is_empty() {
        return false;
    }
    let meta_tokens = edition_tokens(meta_slice);

    if let Some(tf) = target_family {
        let family_aliases: &[&[&str]] = match tf {
            "directors_cut" => &[&["directors", "cut"], &["director", "cut"], &["dc"]],
            "extended" => &[&["extended"], &["extended", "cut"], &["extended", "edition"]],
            "imax" => &[&["imax"]],
            "imax_enhanced" => &[&["imax", "enhanced"]],
            "theatrical" => &[&["theatrical"], &["theatrical", "cut"], &["theatrical", "edition"]],
            "unrated" => &[&["unrated"], &["unrated", "cut"], &["unrated", "edition"]],
            "uncut" => &[&["uncut"], &["uncut", "edition"]],
            "final_cut" => &[&["final", "cut"]],
            "ultimate" => &[&["ultimate"], &["ultimate", "cut"], &["ultimate", "edition"]],
            "special_edition" => &[&["special", "edition"]],
            "collectors_edition" => &[&["collectors", "edition"], &["collector", "edition"]],
            "anniversary_edition" => &[&["anniversary", "edition"]],
            "criterion" => &[&["criterion"], &["criterion", "collection"], &["criterion", "edition"]],
            "open_matte" => &[&["open", "matte"]],
            "remastered" => &[&["remastered"], &["remaster"]],
            "rogue_cut" => &[&["rogue", "cut"]],
            "assembly_cut" => &[&["assembly", "cut"]],
            "redux" => &[&["redux"]],
            "hybrid" => &[&["hybrid"]],
            _ => &[],
        };
        if family_aliases.iter().any(|alias| {
            meta_tokens.len() >= alias.len()
                && meta_tokens
                    .windows(alias.len())
                    .any(|win| win.iter().zip(alias.iter()).all(|(a, b)| a == b))
        }) {
            return true;
        }
    }

    has_contiguous_tokens(&meta_tokens, &target_tokens)
}

/// Build an indexer-friendly secondary search modifier suffix for a version target's
/// `preferred_language` and/or `edition` (stripping apostrophes that commonly break
/// Torznab/Newznab text queries).
///
/// `"English"` is intentionally omitted because standard English scene/P2P release titles rarely
/// include the literal word `"English"` — appending it to an indexer text query causes false
/// zero-result searches. Regional variants emit scene-friendly tokens (`"Dublado"`, `"Latino"`).
pub fn build_target_search_terms(
    preferred_language: Option<&str>,
    edition: Option<&str>,
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(lang) = preferred_language
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let canonical = normalize_target_language(lang).unwrap_or(lang);
        if !canonical.eq_ignore_ascii_case("English") {
            let term = match canonical {
                "Portuguese (Brazil)" => "Dublado",
                "Spanish (Latino)" => "Latino",
                other => other,
            };
            parts.push(term.to_string());
        }
    }
    if let Some(ed) = edition.map(str::trim).filter(|s| !s.is_empty()) {
        let cleaned = ed.replace(['\'', '’'], "");
        let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
        if !collapsed.is_empty() {
            parts.push(collapsed);
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_release_name;

    #[test]
    fn strict_language_rejects_bare_multi_and_vostfr_but_accepts_explicit_french() {
        for ok in [
            "Dune.2021.FRENCH.1080p.BluRay.x264-GRP",
            "Dune.2021.TRUEFRENCH.1080p.WEB-DL.DDP5.1-GRP",
            "Dune.2021.MULTI.VFF.2160p.UHD.BluRay.Remux-GRP",
            "Dune.2021.MULTI.TRUEFRENCH.1080p.BluRay-GRP",
            "Dune.2021.VFQ.1080p.WEB-DL-GRP",
            "Dune.2021.VFI.1080p.BluRay-GRP",
        ] {
            let parsed = parse_release_name(ok);
            assert!(
                release_matches_target_language(ok, &parsed, "French"),
                "expected French match for {ok}, parsed.languages={:?}",
                parsed.languages
            );
        }

        for bad in [
            "Dune.2021.1080p.BluRay.x264-GRP",
            "Dune.2021.MULTI.1080p.BluRay.x264-GRP",
            "Dune.2021.MULTi.2160p.WEB-DL.H265-GRP",
            "Dune.2021.SUBFRENCH.1080p.WEB-DL-GRP",
            "Dune.2021.VOSTFR.1080p.WEB-DL-GRP",
            "Dune.2021.GERMAN.1080p.BluRay-GRP",
            "The.French.Dispatch.2021.1080p.BluRay-GRP",
        ] {
            let parsed = parse_release_name(bad);
            assert!(
                !release_matches_target_language(bad, &parsed, "French"),
                "expected French REJECTION for {bad}, parsed.languages={:?}",
                parsed.languages
            );
        }
    }

    #[test]
    fn strict_edition_enforces_cut_and_accepts_standard_aliases() {
        for ok in [
            "Kingdom.of.Heaven.2005.Directors.Cut.1080p.BluRay-GRP",
            "Kingdom.of.Heaven.2005.Director's.Cut.2160p.UHD.BluRay-GRP",
            "Kingdom.of.Heaven.2005.DC.1080p.BluRay-GRP",
            "Kingdom.of.Heaven.2005.{edition-Director's Cut}.1080p.mkv",
        ] {
            let parsed = parse_release_name(ok);
            assert!(
                release_matches_target_edition(ok, &parsed, "Director's Cut"),
                "expected Director's Cut match for {ok}"
            );
        }

        for bad in [
            "Kingdom.of.Heaven.2005.1080p.BluRay-GRP",
            "Kingdom.of.Heaven.2005.Extended.1080p.BluRay-GRP",
            "Kingdom.of.Heaven.2005.Theatrical.1080p.BluRay-GRP",
        ] {
            let parsed = parse_release_name(bad);
            assert!(
                !release_matches_target_edition(bad, &parsed, "Director's Cut"),
                "expected Director's Cut REJECTION for {bad}"
            );
        }

        // Extended family matches across Extended / Extended Cut / Extended Edition
        let ext_cut = "The.Lord.of.the.Rings.2001.Extended.Cut.2160p.BluRay-GRP";
        assert!(release_matches_target_edition(
            ext_cut,
            &parse_release_name(ext_cut),
            "Extended"
        ));
        assert!(release_matches_target_edition(
            ext_cut,
            &parse_release_name(ext_cut),
            "Extended Edition"
        ));

        // IMAX matches IMAX Enhanced, while IMAX Enhanced rejects plain IMAX
        let imax_enh = "Dune.2021.IMAX.Enhanced.2160p.WEB-DL-GRP";
        let imax_plain = "Dune.2021.IMAX.2160p.WEB-DL-GRP";
        assert!(release_matches_target_edition(
            imax_enh,
            &parse_release_name(imax_enh),
            "IMAX"
        ));
        assert!(!release_matches_target_edition(
            imax_plain,
            &parse_release_name(imax_plain),
            "IMAX Enhanced"
        ));

        // Custom edition phrase
        let custom = "Mad.Max.Fury.Road.2015.Black.and.Chrome.1080p.BluRay-GRP";
        assert!(release_matches_target_edition(
            custom,
            &parse_release_name(custom),
            "Black and Chrome"
        ));
    }

    #[test]
    fn build_search_terms_formats_clean_indexer_modifiers() {
        assert_eq!(build_target_search_terms(None, None), None);
        // English is intentionally omitted so text queries don't miss untagged English releases.
        assert_eq!(build_target_search_terms(Some("English"), None), None);
        assert_eq!(build_target_search_terms(Some("en"), None), None);
        assert_eq!(
            build_target_search_terms(Some("English"), Some("Director's Cut")).as_deref(),
            Some("Directors Cut")
        );
        assert_eq!(
            build_target_search_terms(Some("fr"), None).as_deref(),
            Some("French")
        );
        assert_eq!(
            build_target_search_terms(None, Some("Director's Cut")).as_deref(),
            Some("Directors Cut")
        );
        assert_eq!(
            build_target_search_terms(Some("French"), Some("Director's Cut")).as_deref(),
            Some("French Directors Cut")
        );
    }

    #[test]
    fn regional_language_token_boundaries_and_matching() {
        for bad in [
            "Movie.2024.1080p.CONCEPT-BR.WEB-DL-GRP",
            "Movie.2024.1080p.APTES-LA.WEB-DL-GRP",
        ] {
            let parsed = parse_release_name(bad);
            assert!(
                !parsed
                    .languages
                    .iter()
                    .any(|l| l == "Portuguese (Brazil)" || l == "Spanish (Latino)"),
                "unexpected regional language for {bad}: {:?}",
                parsed.languages
            );
        }

        let pt_br = "Movie.2024.1080p.PT-BR.WEB-DL-GRP";
        let pt_br_parsed = parse_release_name(pt_br);
        assert!(
            pt_br_parsed
                .languages
                .iter()
                .any(|l| l == "Portuguese (Brazil)"),
            "expected Portuguese (Brazil) for {pt_br}: {:?}",
            pt_br_parsed.languages
        );

        let es_419 = "Movie.2024.1080p.ES-419.WEB-DL-GRP";
        let es_419_parsed = parse_release_name(es_419);
        assert!(
            es_419_parsed
                .languages
                .iter()
                .any(|l| l == "Spanish (Latino)"),
            "expected Spanish (Latino) for {es_419}: {:?}",
            es_419_parsed.languages
        );

        let pt_plain = "Movie.2024.1080p.PORTUGUESE.WEB-DL-GRP";
        let pt_plain_parsed = parse_release_name(pt_plain);
        let es_plain = "Movie.2024.1080p.SPANISH.WEB-DL-GRP";
        let es_plain_parsed = parse_release_name(es_plain);

        // Base language matches regional variants.
        assert!(release_matches_target_language(
            pt_br,
            &pt_br_parsed,
            "Portuguese"
        ));
        assert!(release_matches_target_language(
            es_419,
            &es_419_parsed,
            "Spanish"
        ));

        // Regional targets match regional releases and reject plain base-only releases.
        assert!(release_matches_target_language(
            pt_br,
            &pt_br_parsed,
            "Portuguese (Brazil)"
        ));
        assert!(release_matches_target_language(
            pt_br,
            &pt_br_parsed,
            "pt-br"
        ));
        assert!(!release_matches_target_language(
            pt_plain,
            &pt_plain_parsed,
            "Portuguese (Brazil)"
        ));
        assert!(release_matches_target_language(
            es_419,
            &es_419_parsed,
            "Spanish (Latino)"
        ));
        assert!(release_matches_target_language(
            es_419,
            &es_419_parsed,
            "es-419"
        ));
        assert!(release_matches_target_language(
            es_419,
            &es_419_parsed,
            "latino"
        ));
        assert!(!release_matches_target_language(
            es_plain,
            &es_plain_parsed,
            "Spanish (Latino)"
        ));
    }
}
