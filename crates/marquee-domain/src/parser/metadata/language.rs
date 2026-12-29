//! Single-pass O(T) release language extraction aligned with `quality::conditions` normalization.
//!
//! Owns `extract_languages` and `extract_languages_with_tokens`. Does *not* own target-language
//! filtering (`target_match.rs`). Invariants: scans only `meta_start..meta_end`, skips subtitle-only
//! markers (`SUBFRENCH`, `VOSTFR`, `<LANG> SUB/SUBS/SUBTITLES`) from audio language detection, and
//! matches `DUAL AUDIO` via token adjacency (never substring `"DUAL.AUDIO"` inside `"INDIVIDUAL.AUDIO"`).

use super::super::types::{TokenSpan, tokenize_alnum};

pub fn extract_languages(upper: &str) -> Vec<String> {
    let tokens = tokenize_alnum(upper);
    extract_languages_with_tokens(upper, &tokens, 0, upper.len())
}

pub(in crate::parser) fn extract_languages_with_tokens(
    upper: &str,
    tokens: &[TokenSpan<'_>],
    meta_start: usize,
    meta_end: usize,
) -> Vec<String> {
    let bytes = upper.as_bytes();
    let mut langs: Vec<String> = Vec::new();
    let mut push_unique = |name: &str| {
        if !langs.iter().any(|l| l.eq_ignore_ascii_case(name)) {
            langs.push(name.to_string());
        }
    };

    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i];
        if tok.start >= meta_end {
            break;
        }
        if tok.start < meta_start {
            // Allow unambiguous standalone bracketed language tags like `[French]` or `(Spanish)`
            // before the first tech token (e.g. fansub anime `[Group] Title - 01 [French] 1080p`),
            // while skipping leading `[Group]` tags at index 0.
            let is_standalone_bracket_tag = tok.start > 1
                && matches!(
                    (bytes.get(tok.start - 1), bytes.get(tok.start + tok.text.len())),
                    (Some(b'['), Some(b']')) | (Some(b'('), Some(b')'))
                );
            if !is_standalone_bracket_tag {
                i += 1;
                continue;
            }
        }

        // Check two-token language markers (`DUAL AUDIO`, `PT BR`, `ES LA`, `ES 419`, `ES MX`).
        if let Some(next) = tokens.get(i + 1)
            && next.start < meta_end
        {
            match (tok.text, next.text) {
                ("DUAL", "AUDIO") => push_unique("Dual Audio"),
                ("PT", "BR") => push_unique("Portuguese (Brazil)"),
                ("ES", "LA") | ("ES", "419") | ("ES", "MX") => push_unique("Spanish (Latino)"),
                _ => {}
            }
        }

        // Skip `<LANG> SUB` / `<LANG> SUBS` / `<LANG> SUBTITLES` pairs (e.g. `[ENG SUB]`,
        // `KOREAN.ENGLISH.SUBS`) so subtitle-only tags are never misclassified as audio tracks.
        if !matches!(tok.text, "MULTI" | "MULTILINGUAL" | "DUALAUDIO")
            && tokens.get(i + 1).is_some_and(|next| {
                next.start < meta_end
                    && matches!(next.text, "SUB" | "SUBS" | "SUBTITLE" | "SUBTITLES")
            })
        {
            i += 2;
            continue;
        }

        // Single-token O(1) match table aligned with `conditions::normalize_language_code_or_name`.
        // Note: `SUBFRENCH` and `VOSTFR` are subtitle-only markers and intentionally excluded from
        // audio language detection so they never satisfy French audio targets or trip English-only rules.
        let label = match tok.text {
            "MULTI" | "MULTILINGUAL" => Some("Multi"),
            "DUALAUDIO" => Some("Dual Audio"),
            "ENGLISH" | "ENG" => Some("English"),
            "FRENCH" | "TRUEFRENCH" | "VFF" | "VFQ" | "VFI" | "VFB" | "VF2" | "FRA" | "FRE" => {
                Some("French")
            }
            "GERMAN" | "DEUTSCH" | "GER" | "DEU" => Some("German"),
            "SPANISH" | "ESPANOL" | "CASTELLANO" | "SPA" | "ESP" => Some("Spanish"),
            "ITALIAN" | "ITALIANO" | "ITA" => Some("Italian"),
            "JAPANESE" | "JAP" | "JPN" => Some("Japanese"),
            "KOREAN" | "KOR" => Some("Korean"),
            "CHINESE" | "MANDARIN" | "CANTONESE" | "CHI" | "ZHO" => Some("Chinese"),
            "RUSSIAN" | "RUS" => Some("Russian"),
            "PORTUGUESE" | "POR" => Some("Portuguese"),
            "BRAZILIAN" | "PTBR" | "DUBLADO" => Some("Portuguese (Brazil)"),
            "LATINO" | "LAT" | "ESMX" | "ES419" | "ESLA" => Some("Spanish (Latino)"),
            "POLISH" | "PLDUB" | "LEKTOR" | "POL" => Some("Polish"),
            "DUTCH" | "NLD" | "DUT" => Some("Dutch"),
            "FLEMISH" | "VLS" => Some("Flemish"),
            "SWEDISH" | "SWE" => Some("Swedish"),
            "NORWEGIAN" | "NOR" => Some("Norwegian"),
            "DANISH" | "DAN" => Some("Danish"),
            "FINNISH" | "FIN" => Some("Finnish"),
            "HINDI" | "HIN" => Some("Hindi"),
            "ARABIC" | "ARA" => Some("Arabic"),
            "TURKISH" | "TUR" => Some("Turkish"),
            "CZECH" | "CZE" | "CES" => Some("Czech"),
            "HUNGARIAN" | "HUN" => Some("Hungarian"),
            "GREEK" | "GRE" | "ELL" => Some("Greek"),
            "HEBREW" | "HEB" => Some("Hebrew"),
            "THAI" | "THA" => Some("Thai"),
            "VIETNAMESE" | "VIE" => Some("Vietnamese"),
            "UKRAINIAN" | "UKR" => Some("Ukrainian"),
            "ROMANIAN" | "RON" | "RUM" => Some("Romanian"),
            "INDONESIAN" | "IND" => Some("Indonesian"),
            "PERSIAN" | "FARSI" | "FAS" | "PER" => Some("Persian"),
            "SERBIAN" | "SRP" => Some("Serbian"),
            "CROATIAN" | "HRV" => Some("Croatian"),
            "BULGARIAN" | "BUL" => Some("Bulgarian"),
            "TAMIL" | "TAM" => Some("Tamil"),
            "TELUGU" | "TEL" => Some("Telugu"),
            "SLOVAK" | "SLK" | "SLO" => Some("Slovak"),
            "SLOVENIAN" | "SLV" => Some("Slovenian"),
            "MALAY" | "MSA" | "MAY" => Some("Malay"),
            "TAGALOG" | "FILIPINO" | "TGL" | "FIL" => Some("Tagalog"),
            "CATALAN" | "CAT" => Some("Catalan"),
            "ICELANDIC" | "ISL" | "ICE" => Some("Icelandic"),
            "LITHUANIAN" | "LIT" => Some("Lithuanian"),
            "LATVIAN" | "LAV" => Some("Latvian"),
            "ESTONIAN" | "EST" => Some("Estonian"),
            "BENGALI" | "BEN" => Some("Bengali"),
            "MALAYALAM" | "MAL" => Some("Malayalam"),
            "KANNADA" | "KAN" => Some("Kannada"),
            "MARATHI" | "MAR" => Some("Marathi"),
            "URDU" | "URD" => Some("Urdu"),
            "PUNJABI" | "PAN" => Some("Punjabi"),
            _ => None,
        };
        if let Some(name) = label {
            push_unique(name);
        }
        i += 1;
    }

    if langs.is_empty() {
        langs.push("English".to_string());
    }

    langs
}
