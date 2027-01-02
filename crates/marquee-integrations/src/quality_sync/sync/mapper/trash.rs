//! Pure TRaSH Guides (JSON) Custom Format and Quality Profile schema converters.
//!
//! Owns `convert_trash_cf`, `convert_trash_profile`, `map_trash_implementation`, and
//! `map_arr_numeric_field`. Does *not* own Profilarr/Dictionarry YAML mapping
//! (`mapper::profilarr`) or HTTP/DB operations.
//! Invariant: Radarr v5 and Sonarr v4 diverge on numeric `SourceSpecification` and
//! `LanguageSpecification` IDs >= 26; callers must pass `is_sonarr` accurately.

use std::collections::BTreeMap;

use marquee_domain::quality::{
    CANONICAL_QUALITIES, FormatCondition, QualityTierConfig, normalize_external_quality,
};

use super::{build_ordered_tiers, merge_tier_entry, slugify};
use crate::quality_sync::sync::dto::{
    SyncedCustomFormat, SyncedQualityProfile, TrashCustomFormat, TrashQualityProfile,
};

pub(crate) struct ArrCfSpecInput {
    pub(crate) name: String,
    pub(crate) implementation: String,
    pub(crate) negate: bool,
    pub(crate) required: bool,
    pub(crate) fields: serde_json::Map<String, serde_json::Value>,
}

pub(crate) struct ConvertedArrCfSpecs {
    pub(crate) conditions: Vec<FormatCondition>,
    pub(crate) warnings: Vec<String>,
    pub(crate) skipped_required: Option<String>,
}

/// Converts TRaSH Guides or live Sonarr/Radarr `/api/v3/customformat` specifications into
/// Marquee [`FormatCondition`]s, honoring Radarr v5 vs. Sonarr v4 numeric enum divergence.
pub(crate) fn convert_arr_cf_specs(
    cf_name: &str,
    specs: &[ArrCfSpecInput],
    is_sonarr: bool,
) -> ConvertedArrCfSpecs {
    let mut conditions = Vec::with_capacity(specs.len());
    let mut warnings = Vec::new();
    for spec in specs {
        if spec
            .implementation
            .eq_ignore_ascii_case("YearSpecification")
        {
            let min = spec.fields.get("min").and_then(|v| v.as_i64());
            let max = spec.fields.get("max").and_then(|v| v.as_i64());
            if min.is_some() || max.is_some() {
                let pattern = match (min, max) {
                    (Some(a), Some(b)) if b >= a => format!("{a}..{b}"),
                    (Some(a), Some(b)) => {
                        let msg = format!(
                            "YearSpecification '{}' has inverted bounds ({a}..{b})",
                            spec.name
                        );
                        if spec.required {
                            return ConvertedArrCfSpecs {
                                conditions,
                                warnings,
                                skipped_required: Some(format!(
                                    "Skipped CF '{cf_name}': required {msg}"
                                )),
                            };
                        }
                        warnings.push(format!("CF '{cf_name}': skipped optional {msg}"));
                        continue;
                    }
                    (Some(a), None) => format!("{a}.."),
                    (None, Some(b)) => format!("..{b}"),
                    (None, None) => unreachable!(),
                };
                conditions.push(FormatCondition {
                    name: spec.name.clone(),
                    condition_type: "year".to_string(),
                    pattern,
                    negate: spec.negate,
                    required: spec.required,
                });
                continue;
            }
        }
        if spec
            .implementation
            .eq_ignore_ascii_case("SizeSpecification")
        {
            let min = spec
                .fields
                .get("min")
                .and_then(|v| v.as_f64())
                .filter(|&v| v.is_finite() && v >= 0.0);
            let max = spec
                .fields
                .get("max")
                .and_then(|v| v.as_f64())
                .filter(|&v| v.is_finite() && v >= 0.0);
            if min.is_some() || max.is_some() {
                let min_v = min.unwrap_or(0.0);
                let pattern = match max {
                    Some(max_v) if max_v > 0.0 && max_v >= min_v => format!("{min_v}..{max_v}"),
                    Some(max_v) if max_v > 0.0 && max_v < min_v => {
                        let msg = format!(
                            "SizeSpecification '{}' has inverted bounds ({min_v}..{max_v})",
                            spec.name
                        );
                        if spec.required {
                            return ConvertedArrCfSpecs {
                                conditions,
                                warnings,
                                skipped_required: Some(format!(
                                    "Skipped CF '{cf_name}': required {msg}"
                                )),
                            };
                        }
                        warnings.push(format!("CF '{cf_name}': skipped optional {msg}"));
                        continue;
                    }
                    _ => format!("{min_v}.."),
                };
                conditions.push(FormatCondition {
                    name: spec.name.clone(),
                    condition_type: "size".to_string(),
                    pattern,
                    negate: spec.negate,
                    required: spec.required,
                });
                continue;
            }
        }

        let mapped = match spec.fields.get("value") {
            Some(serde_json::Value::String(s)) if !s.trim().is_empty() => {
                map_trash_implementation_strict(&spec.implementation).map(|ct| {
                    let pat = normalize_string_spec_value(ct, s);
                    (ct.to_string(), pat)
                })
            }
            Some(serde_json::Value::Number(n)) => {
                resolve_trash_numeric_spec(&spec.implementation, n, is_sonarr)
            }
            _ => None,
        };

        let Some((condition_type, pattern)) = mapped else {
            let msg = format!(
                "specification '{}' ({}) could not be mapped",
                spec.name, spec.implementation
            );
            if spec.required {
                return ConvertedArrCfSpecs {
                    conditions,
                    warnings,
                    skipped_required: Some(format!("Skipped CF '{cf_name}': required {msg}")),
                };
            }
            warnings.push(format!("CF '{cf_name}': skipped optional {msg}"));
            continue;
        };

        let except_lang = if spec
            .implementation
            .eq_ignore_ascii_case("LanguageSpecification")
        {
            spec.fields
                .get("exceptLanguage")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
        } else {
            false
        };

        conditions.push(FormatCondition {
            name: spec.name.clone(),
            condition_type: if except_lang {
                "language_except".to_string()
            } else {
                condition_type
            },
            pattern,
            negate: spec.negate,
            required: spec.required,
        });
    }

    ConvertedArrCfSpecs {
        conditions,
        warnings,
        skipped_required: None,
    }
}

pub(in crate::quality_sync::sync) fn convert_trash_cf(
    cf: &TrashCustomFormat,
    is_sonarr: bool,
) -> std::result::Result<SyncedCustomFormat, String> {
    let inputs: Vec<ArrCfSpecInput> = cf
        .specifications
        .iter()
        .map(|s| ArrCfSpecInput {
            name: s.name.clone(),
            implementation: s.implementation.clone(),
            negate: s.negate,
            required: s.required,
            fields: s.fields.as_object().cloned().unwrap_or_default(),
        })
        .collect();
    let converted = convert_arr_cf_specs(&cf.name, &inputs, is_sonarr);
    if let Some(reason) = converted.skipped_required {
        return Err(reason);
    }

    Ok(SyncedCustomFormat {
        external_id: format!("trash:{}", cf.trash_id),
        name: cf.name.clone(),
        description: Some(format!("Synced from TRaSH Guides ({})", cf.trash_id)),
        include_when_renaming: cf.include_when_renaming,
        conditions: converted.conditions,
        source: "trash".to_string(),
        trash_scores: cf.trash_scores.clone(),
    })
}

pub(in crate::quality_sync::sync) fn convert_trash_profile(
    prof: &TrashQualityProfile,
    media_type: &str,
    external_slug: Option<String>,
    trash_id_to_ext_id: &BTreeMap<String, String>,
    name_to_ext_id: &BTreeMap<String, String>,
    cf_trash_scores: &BTreeMap<String, BTreeMap<String, i32>>,
) -> SyncedQualityProfile {
    let mut order = Vec::new();
    let mut allowed_map: BTreeMap<String, QualityTierConfig> = BTreeMap::new();
    let mut group_to_best: BTreeMap<String, String> = BTreeMap::new();

    for item in &prof.items {
        if item.items.is_empty() {
            if let Some(canon) = normalize_external_quality(&item.name) {
                merge_tier_entry(
                    &mut order,
                    &mut allowed_map,
                    canon,
                    item.allowed,
                    None,
                    None,
                    None,
                );
            }
        } else {
            let group_name = item.name.trim();
            let group_opt = (!group_name.is_empty()).then(|| group_name.to_string());
            let mut best_in_group: Option<(usize, String)> = None;
            for sub in &item.items {
                if let Some(canon) = normalize_external_quality(sub) {
                    if item.allowed {
                        let rank = CANONICAL_QUALITIES
                            .iter()
                            .position(|c| c.eq_ignore_ascii_case(&canon))
                            .unwrap_or(usize::MAX);
                        if best_in_group.as_ref().is_none_or(|(r, _)| rank < *r) {
                            best_in_group = Some((rank, canon.clone()));
                        }
                    }
                    merge_tier_entry(
                        &mut order,
                        &mut allowed_map,
                        canon,
                        item.allowed,
                        None,
                        None,
                        group_opt.clone(),
                    );
                }
            }
            if let (Some(g), Some((_, best))) = (group_opt, best_in_group) {
                group_to_best.insert(g.to_ascii_lowercase(), best);
            }
        }
    }

    let tiers = build_ordered_tiers(&order, &allowed_map);
    let cutoff = prof
        .cutoff
        .as_deref()
        .and_then(|c| {
            group_to_best
                .get(&c.trim().to_ascii_lowercase())
                .cloned()
                .or_else(|| normalize_external_quality(c))
        })
        .or_else(|| tiers.iter().find(|t| t.allowed).map(|t| t.name.clone()))
        .unwrap_or_else(|| "Bluray-1080p".to_string());

    let mut format_scores = BTreeMap::new();
    // Populate default scores from `formatItems` + CF `trash_scores` first, then layer explicit
    // `profile.formatScores` overrides on top so partial overrides don't drop the remaining items.
    if !prof.format_items.is_empty() {
        let score_set = prof
            .trash_score_set
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("default");
        for (cf_name, tid) in &prof.format_items {
            let key = trash_id_to_ext_id
                .get(tid)
                .cloned()
                .unwrap_or_else(|| format!("trash:{tid}"));
            let scores_map = cf_trash_scores.get(&key).or_else(|| {
                name_to_ext_id
                    .get(&cf_name.to_ascii_lowercase())
                    .and_then(|k| cf_trash_scores.get(k))
            });
            if let Some(map) = scores_map
                && let Some(&score) = map
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(score_set))
                    .map(|(_, v)| v)
                    .or_else(|| {
                        map.iter()
                            .find(|(k, _)| k.eq_ignore_ascii_case("default"))
                            .map(|(_, v)| v)
                    })
            {
                format_scores.insert(key, score);
            }
        }
    }
    for (cf_name, score) in &prof.format_scores {
        if let Some((_, tid)) = prof
            .format_items
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(cf_name))
        {
            let key = trash_id_to_ext_id
                .get(tid)
                .cloned()
                .unwrap_or_else(|| format!("trash:{tid}"));
            format_scores.insert(key, *score);
            continue;
        }
        let lower = cf_name.to_ascii_lowercase();
        let key = name_to_ext_id
            .get(&lower)
            .cloned()
            .unwrap_or_else(|| format!("trash:{}", slugify(cf_name)));
        format_scores.insert(key, *score);
    }

    let language = prof
        .language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|raw| {
            let low = raw.to_ascii_lowercase();
            if low == "any" {
                "any".to_string()
            } else if low == "original" {
                "original".to_string()
            } else {
                marquee_domain::quality::normalize_language_code_or_name(raw)
                    .unwrap_or(raw)
                    .to_string()
            }
        });

    SyncedQualityProfile {
        external_id: format!("trash:{}", prof.trash_id),
        external_slug,
        name: prof.name.clone(),
        media_type: media_type.to_string(),
        language,
        upgrade_allowed: prof.upgrade_allowed,
        cutoff_quality: cutoff,
        min_format_score: prof.min_format_score,
        cutoff_format_score: prof.cutoff_format_score,
        min_upgrade_increment: prof.min_upgrade_increment.max(1),
        qualities: tiers,
        format_scores,
        source: "trash".to_string(),
        trash_score_set: prof.trash_score_set.clone(),
        format_items: prof.format_items.clone(),
    }
}

fn normalize_string_spec_value(cond_type: &str, raw: &str) -> String {
    let trimmed = raw.trim();
    if cond_type == "resolution" && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return format!("{trimmed}p");
    }
    if cond_type == "audio_channels"
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'.')
        && let Ok(f) = trimmed.parse::<f64>()
        && f.is_finite()
        && f > 0.0
        && f <= 32.0
    {
        let formatted = if f.fract() == 0.0 {
            format!("{f:.1}")
        } else {
            format!("{f}")
        };
        return format!("^{}$", formatted.replace('.', r"\."));
    }
    raw.to_string()
}

fn map_trash_implementation_strict(impl_name: &str) -> Option<&'static str> {
    match impl_name.trim().to_ascii_lowercase().as_str() {
        "releasetitlespecification" => Some("release_title"),
        "releasegroupspecification" => Some("release_group"),
        "resolutionspecification" => Some("resolution"),
        "sourcespecification" => Some("source"),
        "qualitymodifierspecification" => Some("quality_modifier"),
        "editionspecification" => Some("edition"),
        "languagespecification" => Some("language"),
        "indexerflagspecification" => Some("indexer_flag"),
        "releasetypespecification" => Some("release_type"),
        "yearspecification" => Some("year"),
        "audiochannelsspecification" => Some("audio_channels"),
        "sizespecification" => Some("size"),
        _ => None,
    }
}

/// Maps a TRaSH Guides / Arr specification implementation class name to Marquee's condition type.
pub fn map_trash_implementation(impl_name: &str) -> &'static str {
    map_trash_implementation_strict(impl_name).unwrap_or("release_title")
}

/// Maps Radarr or Sonarr v3 numeric specification field values to canonical regex patterns.
///
/// Radarr v5 and Sonarr v4 use different integer enums for `SourceSpecification`,
/// `IndexerFlagSpecification` (>= 8), and `LanguageSpecification` (>= 26).
pub fn map_arr_numeric_field(
    impl_name: &str,
    n: &serde_json::Number,
    is_sonarr: bool,
) -> Option<String> {
    let impl_low = impl_name.trim().to_ascii_lowercase();
    if impl_low == "audiochannelsspecification" {
        let f = n.as_f64()?;
        if !f.is_finite() || f <= 0.0 || f > 32.0 {
            return None;
        }
        let formatted = if f.fract() == 0.0 {
            format!("{f:.1}")
        } else {
            format!("{f}")
        };
        return Some(format!("^{}$", formatted.replace('.', r"\.")));
    }
    let v = n.as_i64()?;
    match impl_low.as_str() {
        "resolutionspecification" => Some(format!("{v}p")),
        "releasetypespecification" => match v {
            1 => Some("single_episode".to_string()),
            2 => Some("multi_episode".to_string()),
            3 => Some("season_pack".to_string()),
            _ => None,
        },
        "sourcespecification" => {
            if is_sonarr {
                match v {
                    1 => Some("HDTV".to_string()),
                    2 => Some("Raw-?HD".to_string()),
                    3 => Some("WEB-?DL".to_string()),
                    4 => Some("WEBRip".to_string()),
                    5 => Some("DVD".to_string()),
                    6 => Some("BluRay".to_string()),
                    7 => Some("REMUX".to_string()),
                    _ => None,
                }
            } else {
                match v {
                    1 => Some("CAM".to_string()),
                    2 => Some("TELESYNC".to_string()),
                    3 => Some("TELECINE".to_string()),
                    4 => Some("WORKPRINT".to_string()),
                    5 => Some("DVD".to_string()),
                    6 => Some("HDTV".to_string()),
                    7 => Some("WEB-?DL".to_string()),
                    8 => Some("WEBRip".to_string()),
                    9 => Some("BluRay".to_string()),
                    _ => None,
                }
            }
        }
        "qualitymodifierspecification" => match v {
            1 => Some("REGIONAL".to_string()),
            2 => Some("SCREENER".to_string()),
            3 => Some("RAW-?HD".to_string()),
            4 => Some("BR-?DISK".to_string()),
            5 => Some("REMUX".to_string()),
            _ => None,
        },
        "languagespecification" => match v {
            -2 => Some("Original".to_string()),
            -1 => Some("Any".to_string()),
            0 => Some("Unknown".to_string()),
            1 => Some("English".to_string()),
            2 => Some("French".to_string()),
            3 => Some("Spanish".to_string()),
            4 => Some("German".to_string()),
            5 => Some("Italian".to_string()),
            6 => Some("Danish".to_string()),
            7 => Some("Dutch".to_string()),
            8 => Some("Japanese".to_string()),
            9 => Some("Icelandic".to_string()),
            10 => Some("Chinese".to_string()),
            11 => Some("Russian".to_string()),
            12 => Some("Polish".to_string()),
            13 => Some("Vietnamese".to_string()),
            14 => Some("Swedish".to_string()),
            15 => Some("Norwegian".to_string()),
            16 => Some("Finnish".to_string()),
            17 => Some("Turkish".to_string()),
            18 => Some("Portuguese".to_string()),
            19 => Some("Flemish".to_string()),
            20 => Some("Greek".to_string()),
            21 => Some("Korean".to_string()),
            22 => Some("Hungarian".to_string()),
            23 => Some("Hebrew".to_string()),
            24 => Some("Lithuanian".to_string()),
            25 => Some("Czech".to_string()),
            // IDs >= 26 diverge between Sonarr v4 and Radarr v5 Language enums
            _ if is_sonarr => match v {
                26 => Some("Arabic".to_string()),
                27 => Some("Hindi".to_string()),
                28 => Some("Bulgarian".to_string()),
                29 => Some("Malayalam".to_string()),
                30 => Some("Ukrainian".to_string()),
                31 => Some("Slovak".to_string()),
                32 => Some("Thai".to_string()),
                33 => Some("Portuguese (Brazil)".to_string()),
                34 => Some("Spanish (Latino)".to_string()),
                35 => Some("Romanian".to_string()),
                36 => Some("Latvian".to_string()),
                37 => Some("Persian".to_string()),
                38 => Some("Catalan".to_string()),
                39 => Some("Croatian".to_string()),
                40 => Some("Serbian".to_string()),
                41 => Some("Bosnian".to_string()),
                42 => Some("Estonian".to_string()),
                43 => Some("Tamil".to_string()),
                44 => Some("Indonesian".to_string()),
                45 => Some("Telugu".to_string()),
                46 => Some("Macedonian".to_string()),
                47 => Some("Slovenian".to_string()),
                48 => Some("Bengali".to_string()),
                49 => Some("Kannada".to_string()),
                50 => Some("Albanian".to_string()),
                51 => Some("Afrikaans".to_string()),
                _ => None,
            },
            _ => match v {
                26 => Some("Hindi".to_string()),
                27 => Some("Romanian".to_string()),
                28 => Some("Thai".to_string()),
                29 => Some("Bulgarian".to_string()),
                30 => Some("Portuguese (Brazil)".to_string()),
                31 => Some("Arabic".to_string()),
                32 => Some("Ukrainian".to_string()),
                33 => Some("Persian".to_string()),
                34 => Some("Bengali".to_string()),
                35 => Some("Slovak".to_string()),
                36 => Some("Latvian".to_string()),
                37 => Some("Spanish (Latino)".to_string()),
                38 => Some("Catalan".to_string()),
                39 => Some("Croatian".to_string()),
                40 => Some("Serbian".to_string()),
                41 => Some("Bosnian".to_string()),
                42 => Some("Estonian".to_string()),
                43 => Some("Tamil".to_string()),
                44 => Some("Indonesian".to_string()),
                45 => Some("Macedonian".to_string()),
                46 => Some("Slovenian".to_string()),
                47 => Some("Malayalam".to_string()),
                48 => Some("Kannada".to_string()),
                49 => Some("Albanian".to_string()),
                50 => Some("Afrikaans".to_string()),
                51 => Some("Telugu".to_string()),
                52 => Some("Marathi".to_string()),
                53 => Some("Punjabi".to_string()),
                54 => Some("Gujarati".to_string()),
                55 => Some("Sinhala".to_string()),
                _ => None,
            },
        },
        "indexerflagspecification" => {
            if is_sonarr {
                // Sonarr v4 IndexerFlags enum differs from Radarr v5 for values >= 8.
                match v {
                    1 => Some("G_Freeleech".to_string()),
                    2 => Some("G_Halfleech".to_string()),
                    4 => Some("G_DoubleUpload".to_string()),
                    8 => Some("G_Internal".to_string()),
                    16 => Some("G_Scene".to_string()),
                    32 => Some("G_Freeleech75".to_string()),
                    64 => Some("G_Freeleech25".to_string()),
                    128 => Some("G_Nuked".to_string()),
                    _ => None,
                }
            } else {
                match v {
                    1 => Some("G_Freeleech".to_string()),
                    2 => Some("G_Halfleech".to_string()),
                    4 => Some("G_DoubleUpload".to_string()),
                    8 => Some("PTP_Golden".to_string()),
                    16 => Some("PTP_Approved".to_string()),
                    32 => Some("G_Internal".to_string()),
                    64 => Some("G_Scene".to_string()),
                    128 => Some("G_Freeleech75".to_string()),
                    256 => Some("G_Freeleech25".to_string()),
                    512 => Some("G_Nuked".to_string()),
                    _ => None,
                }
            }
        }
        _ => None,
    }
}

fn resolve_trash_numeric_spec(
    impl_name: &str,
    n: &serde_json::Number,
    is_sonarr: bool,
) -> Option<(String, String)> {
    let impl_low = impl_name.trim().to_ascii_lowercase();
    let cond_type = map_trash_implementation_strict(&impl_low)?;
    if let Some(v) = n.as_i64() {
        if impl_low == "sourcespecification" {
            if is_sonarr && matches!(v, 2 | 7) {
                return map_arr_numeric_field(&impl_low, n, is_sonarr)
                    .map(|pat| ("quality_modifier".to_string(), pat));
            }
            if !is_sonarr {
                match v {
                    3 => return Some(("release_title".to_string(), r"\b(?:TELECINE|TC)\b".to_string())),
                    4 => return Some(("release_title".to_string(), r"\b(?:WORKPRINT|WP)\b".to_string())),
                    _ => {}
                }
            }
        } else if impl_low == "qualitymodifierspecification" && v == 2 {
            return Some((
                "release_title".to_string(),
                r"\b(?:SCREENER|SCR|DVDSCR|BDSCR)\b".to_string(),
            ));
        }
    }
    map_arr_numeric_field(&impl_low, n, is_sonarr).map(|pat| (cond_type.to_string(), pat))
}

#[cfg(test)]
mod phase0_trash_tests {
    use super::*;
    use crate::quality_sync::sync::dto::TrashSpecification;

    #[test]
    fn except_language_emits_language_except_without_flipping_negate() {
        let cf = TrashCustomFormat {
            trash_id: "test-not-eng".to_string(),
            name: "Not English".to_string(),
            include_when_renaming: false,
            trash_scores: BTreeMap::new(),
            specifications: vec![TrashSpecification {
                name: "Not English".to_string(),
                implementation: "LanguageSpecification".to_string(),
                negate: false,
                required: true,
                fields: serde_json::json!({
                    "value": 1,
                    "exceptLanguage": true
                }),
            }],
        };
        let converted = convert_trash_cf(&cf, false).expect("convert cf");
        assert_eq!(converted.conditions.len(), 1);
        assert_eq!(converted.conditions[0].condition_type, "language_except");
        assert!(!converted.conditions[0].negate);
        assert_eq!(converted.conditions[0].pattern, "English");
    }

    #[test]
    fn release_type_specification_maps_season_pack() {
        let cf = TrashCustomFormat {
            trash_id: "test-season-pack".to_string(),
            name: "Season Pack".to_string(),
            include_when_renaming: false,
            trash_scores: BTreeMap::new(),
            specifications: vec![TrashSpecification {
                name: "Season Pack".to_string(),
                implementation: "ReleaseTypeSpecification".to_string(),
                negate: false,
                required: true,
                fields: serde_json::json!({
                    "value": 3
                }),
            }],
        };
        let converted = convert_trash_cf(&cf, true).expect("convert cf");
        assert_eq!(converted.conditions[0].condition_type, "release_type");
        assert_eq!(converted.conditions[0].pattern, "season_pack");
    }

    #[test]
    fn year_audio_channels_and_regional_languages_map_cleanly() {
        let cf = TrashCustomFormat {
            trash_id: "test-track-a".to_string(),
            name: "Track A Specs".to_string(),
            include_when_renaming: false,
            trash_scores: BTreeMap::new(),
            specifications: vec![
                TrashSpecification {
                    name: "2020s".to_string(),
                    implementation: "YearSpecification".to_string(),
                    negate: false,
                    required: true,
                    fields: serde_json::json!({ "min": 2020, "max": 2025 }),
                },
                TrashSpecification {
                    name: "7.1".to_string(),
                    implementation: "AudioChannelsSpecification".to_string(),
                    negate: false,
                    required: true,
                    fields: serde_json::json!({ "value": "^7\\.1$" }),
                },
                TrashSpecification {
                    name: "PT-BR".to_string(),
                    implementation: "LanguageSpecification".to_string(),
                    negate: false,
                    required: false,
                    fields: serde_json::json!({ "value": 30 }),
                },
            ],
        };
        let converted = convert_trash_cf(&cf, false).expect("convert cf");
        assert_eq!(converted.conditions[0].condition_type, "year");
        assert_eq!(converted.conditions[0].pattern, "2020..2025");
        assert_eq!(converted.conditions[1].condition_type, "audio_channels");
        assert_eq!(converted.conditions[2].pattern, "Portuguese (Brazil)");

        assert_eq!(
            map_arr_numeric_field("LanguageSpecification", &serde_json::json!(33).as_number().unwrap().clone(), true).as_deref(),
            Some("Portuguese (Brazil)")
        );
        assert_eq!(
            map_arr_numeric_field("LanguageSpecification", &serde_json::json!(34).as_number().unwrap().clone(), true).as_deref(),
            Some("Spanish (Latino)")
        );
        assert_eq!(
            map_arr_numeric_field("LanguageSpecification", &serde_json::json!(37).as_number().unwrap().clone(), false).as_deref(),
            Some("Spanish (Latino)")
        );
    }

    #[test]
    fn audio_channels_numeric_floats_and_integers_map_to_regex() {
        let cf = TrashCustomFormat {
            trash_id: "test-audio-ch-num".to_string(),
            name: "Surround Audio".to_string(),
            include_when_renaming: false,
            trash_scores: BTreeMap::new(),
            specifications: vec![
                TrashSpecification {
                    name: "5.1".to_string(),
                    implementation: "AudioChannelsSpecification".to_string(),
                    negate: false,
                    required: false,
                    fields: serde_json::json!({ "value": 5.1 }),
                },
                TrashSpecification {
                    name: "7.1".to_string(),
                    implementation: "AudioChannelsSpecification".to_string(),
                    negate: false,
                    required: false,
                    fields: serde_json::json!({ "value": 7.1 }),
                },
                TrashSpecification {
                    name: "Stereo".to_string(),
                    implementation: "AudioChannelsSpecification".to_string(),
                    negate: false,
                    required: false,
                    fields: serde_json::json!({ "value": 2 }),
                },
            ],
        };
        let converted = convert_trash_cf(&cf, false).expect("convert cf");
        assert_eq!(converted.conditions.len(), 3);
        assert_eq!(converted.conditions[0].condition_type, "audio_channels");
        assert_eq!(converted.conditions[0].pattern, r"^5\.1$");
        assert_eq!(converted.conditions[1].condition_type, "audio_channels");
        assert_eq!(converted.conditions[1].pattern, r"^7\.1$");
        assert_eq!(converted.conditions[2].condition_type, "audio_channels");
        assert_eq!(converted.conditions[2].pattern, r"^2\.0$");

        let cf_51 = marquee_domain::quality::compiled::CompiledCustomFormat::compile(
            marquee_domain::quality::CustomFormat {
                id: marquee_domain::CustomFormatId::new(1),
                name: "5.1".to_string(),
                description: None,
                category: "audio".to_string(),
                include_when_renaming: false,
                conditions: vec![converted.conditions[0].clone()],
                source: "trash".to_string(),
                external_id: None,
            },
        );
        let title_51 = "Movie.2024.1080p.WEB-DL.DDP5.1-GRP";
        let title_71 = "Movie.2024.1080p.WEB-DL.TrueHD.7.1-GRP";
        assert!(marquee_domain::quality::matches_custom_format(
            title_51,
            &marquee_domain::parser::parse_release_name(title_51),
            &cf_51,
        ));
        assert!(!marquee_domain::quality::matches_custom_format(
            title_71,
            &marquee_domain::parser::parse_release_name(title_71),
            &cf_51,
        ));
    }
}
