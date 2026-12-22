//! BCP-47 language and ISO 3166-1 region mappers for TheTVDB v4 API codes.
//!
//! Owns pure mapping functions (`bcp47_to_tvdb_lang`, `iso2_to_tvdb_country`) converting
//! Marquee's `MetadataSettings.language` / `region` values into TVDB v4's 3-letter ISO 639-2
//! language and ISO 3166-1 alpha-3 country codes. Does *not* perform HTTP calls (`tvdb::mod`).

/// Maps a BCP-47 tag (e.g. `"en-US"`, `"de-DE"`, `"pt-BR"`, `"zh-TW"`) or TVDB/ISO 639-2 code
/// to TheTVDB v4's lowercase language ID (e.g. `"eng"`, `"deu"`, `"pt"`, `"zhtw"`).
pub fn bcp47_to_tvdb_lang(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = trimmed.replace('_', "-").to_ascii_lowercase();
    // TVDB v4 uses dedicated language IDs for Brazilian Portuguese (`"pt"`) and Traditional
    // Chinese (`"zhtw"`) distinct from European Portuguese (`"por"`) and Simplified Chinese (`"zho"`).
    if normalized == "pt-br" || normalized.starts_with("pt-br-") {
        return Some("pt");
    }
    if normalized == "zhtw"
        || normalized == "zh-tw"
        || normalized == "zh-hk"
        || normalized == "zh-mo"
        || normalized == "zh-hant"
        || normalized.starts_with("zh-hant-")
    {
        return Some("zhtw");
    }

    let primary = normalized.split('-').next().unwrap_or("");
    match primary {
        "en" | "eng" => Some("eng"),
        "de" | "deu" | "ger" => Some("deu"),
        "fr" | "fra" | "fre" => Some("fra"),
        "es" | "spa" => Some("spa"),
        "it" | "ita" => Some("ita"),
        "pt" | "por" => Some("por"),
        "nl" | "nld" | "dut" => Some("nld"),
        "ja" | "jpn" => Some("jpn"),
        "ko" | "kor" => Some("kor"),
        "zh" | "zho" | "chi" => Some("zho"),
        "ru" | "rus" => Some("rus"),
        "pl" | "pol" => Some("pol"),
        "sv" | "swe" => Some("swe"),
        "no" | "nb" | "nn" | "nor" => Some("nor"),
        "da" | "dan" => Some("dan"),
        "fi" | "fin" => Some("fin"),
        "tr" | "tur" => Some("tur"),
        "ar" | "ara" => Some("ara"),
        "he" | "heb" => Some("heb"),
        "cs" | "ces" | "cze" => Some("ces"),
        "hu" | "hun" => Some("hun"),
        "el" | "ell" | "gre" => Some("ell"),
        "th" | "tha" => Some("tha"),
        "vi" | "vie" => Some("vie"),
        "uk" | "ukr" => Some("ukr"),
        "ro" | "ron" | "rum" => Some("ron"),
        "id" | "ind" => Some("ind"),
        _ => None,
    }
}

/// Maps an ISO 3166-1 alpha-2 region code (e.g. `"US"`, `"GB"`, `"JP"`) or alpha-3 code
/// to TheTVDB v4's lowercase 3-letter country code (e.g. `"usa"`, `"gbr"`, `"jpn"`).
pub fn iso2_to_tvdb_country(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "US" | "USA" => Some("usa"),
        "GB" | "UK" | "GBR" => Some("gbr"),
        "CA" | "CAN" => Some("can"),
        "AU" | "AUS" => Some("aus"),
        "DE" | "DEU" => Some("deu"),
        "FR" | "FRA" => Some("fra"),
        "ES" | "ESP" => Some("esp"),
        "MX" | "MEX" => Some("mex"),
        "IT" | "ITA" => Some("ita"),
        "BR" | "BRA" => Some("bra"),
        "NL" | "NLD" => Some("nld"),
        "JP" | "JPN" => Some("jpn"),
        "KR" | "KOR" => Some("kor"),
        "CN" | "CHN" => Some("chn"),
        "SE" | "SWE" => Some("swe"),
        "NO" | "NOR" => Some("nor"),
        "DK" | "DNK" => Some("dnk"),
        "FI" | "FIN" => Some("fin"),
        "PL" | "POL" => Some("pol"),
        "IN" | "IND" => Some("ind"),
        "NZ" | "NZL" => Some("nzl"),
        "IE" | "IRL" => Some("irl"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_bcp47_and_regions_to_tvdb_codes() {
        assert_eq!(bcp47_to_tvdb_lang("en-US"), Some("eng"));
        assert_eq!(bcp47_to_tvdb_lang("de-DE"), Some("deu"));
        assert_eq!(bcp47_to_tvdb_lang("ja-JP"), Some("jpn"));
        assert_eq!(bcp47_to_tvdb_lang("zh-CN"), Some("zho"));
        assert_eq!(bcp47_to_tvdb_lang("zh-Hans"), Some("zho"));
        assert_eq!(bcp47_to_tvdb_lang("zh-TW"), Some("zhtw"));
        assert_eq!(bcp47_to_tvdb_lang("zh-HK"), Some("zhtw"));
        assert_eq!(bcp47_to_tvdb_lang("zh_Hant_TW"), Some("zhtw"));
        assert_eq!(bcp47_to_tvdb_lang("pt-BR"), Some("pt"));
        assert_eq!(bcp47_to_tvdb_lang("pt_BR"), Some("pt"));
        assert_eq!(bcp47_to_tvdb_lang("pt-PT"), Some("por"));
        assert_eq!(bcp47_to_tvdb_lang("por"), Some("por"));
        assert_eq!(bcp47_to_tvdb_lang("fra"), Some("fra"));
        assert_eq!(bcp47_to_tvdb_lang(""), None);

        assert_eq!(iso2_to_tvdb_country("US"), Some("usa"));
        assert_eq!(iso2_to_tvdb_country("GB"), Some("gbr"));
        assert_eq!(iso2_to_tvdb_country("JP"), Some("jpn"));
        assert_eq!(iso2_to_tvdb_country("deu"), Some("deu"));
        assert_eq!(iso2_to_tvdb_country("ZZ"), None);
    }
}
