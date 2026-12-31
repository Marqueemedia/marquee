//! Canonical BCP-47 subtitle language normalization, matching, provider wire codes, and
//! Plex/Jellyfin/Emby sidecar filename formatting.
//!
//! Does *not* own HTTP requests or disk naming templates (`naming/`).
//! Invariants: keeps regional/script subtags distinct (`pt-BR` != `pt-PT`, `zh-Hans` != `zh-Hant`)
//! while allowing an unqualified primary language tag (`en`, `pt`) to match regional variants.

use crate::enums::{HiTagStyle, SubtitleFormat};

/// Normalizes ISO-639-1, ISO-639-2/B, ISO-639-2/T, common names, and provider-specific quirk
/// codes into canonical BCP-47 tags (e.g. `pb` -> `pt-BR`, `chs` -> `zh-Hans`, `eng` -> `en`).
pub fn canonicalize_subtitle_language(raw: &str) -> Option<String> {
    let lower = raw.trim().replace('_', "-").to_ascii_lowercase();
    if lower.is_empty() || lower.len() > 24 {
        return None;
    }
    let mapped = match lower.as_str() {
        "en" | "eng" | "english" => "en",
        "es" | "spa" | "spanish" => "es",
        "es-419" | "es-mx" | "es-la" | "lat" | "spl" | "spanish-latin-america" => "es-419",
        "es-es" | "spanish-spain" => "es-ES",
        "fr" | "fre" | "fra" | "french" => "fr",
        "fr-ca" | "french-canada" => "fr-CA",
        "de" | "ger" | "deu" | "german" => "de",
        "it" | "ita" | "italian" => "it",
        "pt" | "por" | "portuguese" => "pt",
        "pt-br" | "pb" | "pob" | "pobr" | "br-pt" | "brazilian-portuguese" => "pt-BR",
        "pt-pt" | "european-portuguese" => "pt-PT",
        "ja" | "jpn" | "japanese" => "ja",
        "ko" | "kor" | "korean" => "ko",
        "zh" | "chi" | "zho" | "chinese" => "zh",
        "zh-cn" | "zh-hans" | "zh-sg" | "chs" | "sc" | "chinese-simplified" => "zh-Hans",
        "zh-tw" | "zh-hant" | "zh-hk" | "cht" | "tc" | "chinese-traditional" => "zh-Hant",
        "ru" | "rus" | "russian" => "ru",
        "pl" | "pol" | "polish" => "pl",
        "nl" | "dut" | "nld" | "dutch" => "nl",
        "sv" | "swe" | "swedish" => "sv",
        "nb" | "nob" | "nor" | "no" | "norwegian" => "nb",
        "da" | "dan" | "danish" => "da",
        "fi" | "fin" | "finnish" => "fi",
        "ar" | "ara" | "arabic" => "ar",
        "he" | "heb" | "iw" | "hebrew" => "he",
        "hi" | "hin" | "hindi" => "hi",
        "tr" | "tur" | "turkish" => "tr",
        "uk" | "ukr" | "ukrainian" => "uk",
        "cs" | "cze" | "ces" | "czech" => "cs",
        "el" | "gre" | "ell" | "greek" => "el",
        "ro" | "rum" | "ron" | "romanian" => "ro",
        "hu" | "hun" | "hungarian" => "hu",
        "vi" | "vie" | "vietnamese" => "vi",
        "th" | "tha" | "thai" => "th",
        "id" | "ind" | "indonesian" => "id",
        "fa" | "per" | "fas" | "farsi" | "persian" | "farsi-persian" => "fa",
        "bg" | "bul" | "bulgarian" => "bg",
        "hr" | "hrv" | "croatian" => "hr",
        "sr" | "srp" | "serbian" => "sr",
        "sk" | "slo" | "slk" | "slovak" => "sk",
        "sl" | "slv" | "slovenian" => "sl",
        "und" | "unk" => "und",
        other => {
            // Accept strict ISO-639 primary or `ll-RR` / `ll-Ssss` / `ll-NNN` BCP-47 tags.
            let mut parts = other.split('-');
            let primary = parts.next()?;
            let primary_ok =
                (2..=3).contains(&primary.len()) && primary.bytes().all(|b| b.is_ascii_lowercase());
            if !primary_ok {
                return None;
            }
            if let Some(sub) = parts.next() {
                if parts.next().is_some() {
                    return None;
                }
                let sub_ok = (sub.len() == 2 && sub.bytes().all(|b| b.is_ascii_lowercase()))
                    || (sub.len() == 3 && sub.bytes().all(|b| b.is_ascii_digit()))
                    || (sub.len() == 4 && sub.bytes().all(|b| b.is_ascii_lowercase()));
                if !sub_ok {
                    return None;
                }
                if sub.len() == 2 {
                    return Some(format!("{primary}-{}", sub.to_ascii_uppercase()));
                }
                if sub.len() == 4 {
                    let mut chars = sub.chars();
                    let first = chars.next()?.to_ascii_uppercase();
                    return Some(format!("{primary}-{first}{}", chars.as_str()));
                }
                return Some(format!("{primary}-{sub}"));
            }
            return Some(primary.to_string());
        }
    };
    Some(mapped.to_string())
}

/// Returns `true` when `candidate` satisfies `wanted`. Exact canonical tags always match;
/// regional/script tags remain distinct (`pt-BR` != `pt-PT`, `zh-Hans` != `zh-Hant`), while an
/// unqualified primary tag (`en`, `pt`) matches regional variants (`en-US`, `pt-BR`).
pub fn subtitle_languages_match(wanted: &str, candidate: &str) -> bool {
    let (Some(w), Some(c)) = (
        canonicalize_subtitle_language(wanted),
        canonicalize_subtitle_language(candidate),
    ) else {
        return false;
    };
    if w == "und" || c == "und" {
        return false;
    }
    if w.eq_ignore_ascii_case(&c) {
        return true;
    }
    match (w.split_once('-'), c.split_once('-')) {
        (None, Some((c_base, _))) => w.eq_ignore_ascii_case(c_base),
        (Some((w_base, _)), None) => w_base.eq_ignore_ascii_case(&c),
        _ => false,
    }
}

/// Maps a canonical language tag to OpenSubtitles.com REST v1 `languages` query code.
pub fn to_opensubtitles_lang_code(raw: &str) -> String {
    let canon = canonicalize_subtitle_language(raw).unwrap_or_else(|| raw.to_ascii_lowercase());
    match canon.as_str() {
        "pt-BR" => "pt-br".to_string(),
        "pt-PT" => "pt-pt".to_string(),
        "zh-Hans" => "zh-cn".to_string(),
        "zh-Hant" => "zh-tw".to_string(),
        "es-419" => "es".to_string(),
        "es-ES" => "es".to_string(),
        "fr-CA" => "fr".to_string(),
        "nb" => "no".to_string(),
        other => other.to_ascii_lowercase(),
    }
}

/// Maps a canonical language tag to SubDL REST v1 uppercase `languages` query code.
pub fn to_subdl_lang_code(raw: &str) -> String {
    let canon = canonicalize_subtitle_language(raw).unwrap_or_else(|| raw.to_ascii_lowercase());
    match canon.as_str() {
        "pt-BR" => "BR_PT".to_string(),
        "zh-Hans" | "zh-Hant" | "zh" => "ZH".to_string(),
        "es-419" | "es-ES" => "ES".to_string(),
        "fr-CA" => "FR".to_string(),
        "nb" => "NO".to_string(),
        other => other.split('-').next().unwrap_or(other).to_ascii_uppercase(),
    }
}

/// Maps a canonical language tag to SubSource REST v1 `language` query name.
pub fn to_subsource_lang_name(raw: &str) -> String {
    let canon = canonicalize_subtitle_language(raw).unwrap_or_else(|| raw.to_ascii_lowercase());
    match canon.as_str() {
        "en" => "english",
        "es" | "es-ES" => "spanish",
        "es-419" => "spanish_latin_america",
        "fr" | "fr-CA" => "french",
        "de" => "german",
        "it" => "italian",
        "pt" | "pt-PT" => "portuguese",
        "pt-BR" => "brazilian_portuguese",
        "ja" => "japanese",
        "ko" => "korean",
        "zh" | "zh-Hans" => "chinese_simplified",
        "zh-Hant" => "chinese_traditional",
        "ru" => "russian",
        "pl" => "polish",
        "nl" => "dutch",
        "sv" => "swedish",
        "nb" => "norwegian",
        "da" => "danish",
        "fi" => "finnish",
        "ar" => "arabic",
        "he" => "hebrew",
        "hi" => "hindi",
        "tr" => "turkish",
        "uk" => "ukrainian",
        "cs" => "czech",
        "el" => "greek",
        "ro" => "romanian",
        "hu" => "hungarian",
        "vi" => "vietnamese",
        "th" => "thai",
        "id" => "indonesian",
        "fa" => "farsi_persian",
        "bg" => "bulgarian",
        "hr" => "croatian",
        "sr" => "serbian",
        "sk" => "slovak",
        "sl" => "slovenian",
        other => return other.to_ascii_lowercase(),
    }
    .to_string()
}

/// Maps a canonical language tag to ISO-639-2/B code used by Subvault (ex-Gestdown).
pub fn to_subvault_iso639_2b(raw: &str) -> String {
    let canon = canonicalize_subtitle_language(raw).unwrap_or_else(|| raw.to_ascii_lowercase());
    let base = canon.split('-').next().unwrap_or(&canon);
    match base {
        "en" => "eng",
        "es" => "spa",
        "fr" => "fre",
        "de" => "ger",
        "it" => "ita",
        "pt" => "por",
        "ja" => "jpn",
        "ko" => "kor",
        "zh" => "chi",
        "ru" => "rus",
        "pl" => "pol",
        "nl" => "dut",
        "sv" => "swe",
        "nb" | "no" => "nor",
        "da" => "dan",
        "fi" => "fin",
        "ar" => "ara",
        "he" => "heb",
        "hi" => "hin",
        "tr" => "tur",
        "uk" => "ukr",
        "cs" => "cze",
        "el" => "gre",
        "ro" => "rum",
        "hu" => "hun",
        "vi" => "vie",
        "th" => "tha",
        "id" => "ind",
        "fa" => "per",
        "bg" => "bul",
        "hr" => "hrv",
        "sr" => "srp",
        "sk" => "slo",
        "sl" => "slv",
        other => return other.to_ascii_lowercase(),
    }
    .to_string()
}

/// Formats a Plex/Jellyfin/Emby-compatible external subtitle sidecar filename.
pub fn format_subtitle_sidecar_filename(
    video_stem: &str,
    language: &str,
    forced: bool,
    hearing_impaired: bool,
    hi_tag_style: HiTagStyle,
    mark_default_flag: bool,
    format: SubtitleFormat,
) -> String {
    let canon = canonicalize_subtitle_language(language).unwrap_or_else(|| "und".to_string());
    let mut name = format!("{video_stem}.{canon}");
    if forced {
        name.push_str(".forced");
    }
    if hearing_impaired {
        name.push('.');
        name.push_str(hi_tag_style.as_str());
    }
    if mark_default_flag {
        name.push_str(".default");
    }
    let ext = match format {
        SubtitleFormat::Ass => "ass",
        SubtitleFormat::Vtt => "vtt",
        SubtitleFormat::Vobsub => "sub",
        _ => "srt",
    };
    name.push('.');
    name.push_str(ext);
    name
}
