//! Pure TRaSH Guides (JSON) and Profilarr/Dictionarry (YAML) schema converters and slug helpers.
//!
//! Owns `convert_profilarr_cf`, `convert_trash_cf`, `convert_profilarr_profile`,
//! `convert_trash_profile`, `map_trash_implementation`, `map_arr_numeric_field`, `slug_from_url`,
//! and `slugify`. Does *not* perform HTTP or DB I/O (`sync::fetch`, `marquee-core`).
//! Invariant: Radarr v5 and Sonarr v4 diverge on numeric `SourceSpecification` and
//! `LanguageSpecification` IDs >= 26; `is_sonarr` must be passed accurately.

use std::collections::{BTreeMap, BTreeSet};

use marquee_domain::quality::{
    CANONICAL_QUALITIES, FormatCondition, QualityTierConfig, normalize_external_quality,
};

use super::MAX_QUALITY_NESTING_DEPTH;
use super::dto::{
    ProfilarrCustomFormat, ProfilarrCutoff, ProfilarrQualityEntry, ProfilarrQualityProfile,
    SyncedCustomFormat, SyncedQualityProfile, TrashCustomFormat, TrashQualityProfile,
};

pub(super) fn is_sonarr_media_type(media_type: &str) -> bool {
    matches!(
        media_type.trim().to_ascii_lowercase().as_str(),
        "tv" | "series" | "anime"
    )
}

fn map_profilarr_source(raw: &str) -> (&'static str, String) {
    match raw.trim().to_ascii_lowercase().as_str() {
        "bluray" | "blu-ray" => ("source", "BluRay".to_string()),
        "bluray_raw" | "blurayraw" | "remux" => ("quality_modifier", "REMUX".to_string()),
        "webdl" | "web_dl" | "web-dl" | "web" => ("source", "WEB-?DL".to_string()),
        "webrip" | "web_rip" | "web-rip" => ("source", "WEBRip".to_string()),
        "hdtv" | "tv" | "television" => ("source", "HDTV".to_string()),
        "television_raw" | "televisionraw" | "raw_hd" | "rawhd" => {
            ("quality_modifier", "Raw-?HD".to_string())
        }
        "dvd" => ("source", "DVD".to_string()),
        "cam" => ("source", "CAM".to_string()),
        "telesync" => ("source", "TELESYNC".to_string()),
        "telecine" => ("release_title", r"\b(?:TELECINE|TC)\b".to_string()),
        "workprint" => ("release_title", r"\b(?:WORKPRINT|WP)\b".to_string()),
        other => ("source", other.to_string()),
    }
}

fn map_profilarr_quality_modifier(raw: &str) -> (&'static str, String) {
    match raw.trim().to_ascii_lowercase().as_str() {
        "remux" => ("quality_modifier", "REMUX".to_string()),
        "brdisk" | "br-disk" | "br_disk" => ("quality_modifier", "BR-?DISK".to_string()),
        "rawhd" | "raw-hd" | "raw_hd" => ("quality_modifier", "RAW-?HD".to_string()),
        "regional" => ("quality_modifier", "REGIONAL".to_string()),
        "screener" => (
            "release_title",
            r"\b(?:SCREENER|SCR|DVDSCR|BDSCR)\b".to_string(),
        ),
        other => ("quality_modifier", other.to_string()),
    }
}

pub(super) fn convert_profilarr_cf(
    cf: &ProfilarrCustomFormat,
    external_id: &str,
) -> std::result::Result<SyncedCustomFormat, String> {
    let mut conditions = Vec::with_capacity(cf.conditions.len());
    for c in &cf.conditions {
        let fallback_pat = c
            .pattern
            .as_deref()
            .or(c.regex.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let type_lower = c.cond_type.trim().to_ascii_lowercase();
        let resolved: Option<(String, String, bool)> = match type_lower.as_str() {
            "size" => {
                let min = c.min.filter(|&v| v.is_finite() && v >= 0.0);
                let max = c.max.filter(|&v| v.is_finite() && v >= 0.0);
                if min.is_some() || max.is_some() {
                    let min_v = min.unwrap_or(0.0);
                    let pat = match max {
                        Some(max_v) if max_v > 0.0 && max_v >= min_v => format!("{min_v}..{max_v}"),
                        _ => format!("{min_v}.."),
                    };
                    Some(("size".to_string(), pat, c.negate))
                } else {
                    fallback_pat.map(|p| ("size".to_string(), p.to_string(), c.negate))
                }
            }
            "source" => {
                if let Some(src) = c.source.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let (ct, pat) = map_profilarr_source(src);
                    Some((ct.to_string(), pat, c.negate))
                } else {
                    fallback_pat.map(|p| ("source".to_string(), p.to_string(), c.negate))
                }
            }
            "resolution" => {
                if let Some(res) = c
                    .resolution
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let pat = if res.bytes().all(|b| b.is_ascii_digit()) {
                        format!("{res}p")
                    } else {
                        res.to_string()
                    };
                    Some(("resolution".to_string(), pat, c.negate))
                } else {
                    fallback_pat.map(|p| ("resolution".to_string(), p.to_string(), c.negate))
                }
            }
            "quality_modifier" => {
                if let Some(qm) = c
                    .quality_modifier
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let (ct, pat) = map_profilarr_quality_modifier(qm);
                    Some((ct.to_string(), pat, c.negate))
                } else {
                    fallback_pat.map(|p| ("quality_modifier".to_string(), p.to_string(), c.negate))
                }
            }
            "language" => {
                let lang = c
                    .language
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or(fallback_pat);
                lang.map(|p| {
                    (
                        "language".to_string(),
                        p.to_string(),
                        c.negate ^ c.except_language,
                    )
                })
            }
            "indexer_flag" => {
                let fl = c
                    .flag
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or(fallback_pat);
                fl.map(|p| ("indexer_flag".to_string(), p.to_string(), c.negate))
            }
            _ => fallback_pat.map(|p| (c.cond_type.clone(), p.to_string(), c.negate)),
        };

        let Some((condition_type, pattern, negate)) = resolved else {
            if c.required {
                return Err(format!(
                    "Skipped Profilarr CF '{}': required condition '{}' has no pattern",
                    cf.name, c.name
                ));
            }
            continue;
        };
        conditions.push(FormatCondition {
            name: if c.name.trim().is_empty() {
                condition_type.clone()
            } else {
                c.name.clone()
            },
            condition_type,
            pattern,
            negate,
            required: c.required,
        });
    }

    Ok(SyncedCustomFormat {
        external_id: external_id.to_string(),
        name: cf.name.clone(),
        description: cf.description.clone(),
        include_when_renaming: cf.include_when_renaming,
        conditions,
        source: "profilarr".to_string(),
        trash_scores: BTreeMap::new(),
    })
}

pub(super) fn convert_trash_cf(
    cf: &TrashCustomFormat,
    is_sonarr: bool,
) -> std::result::Result<SyncedCustomFormat, String> {
    let mut conditions = Vec::with_capacity(cf.specifications.len());
    for spec in &cf.specifications {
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
            Some(serde_json::Value::String(s)) if !s.trim().is_empty() => Some((
                map_trash_implementation(&spec.implementation).to_string(),
                s.clone(),
            )),
            Some(serde_json::Value::Number(n)) => {
                resolve_trash_numeric_spec(&spec.implementation, n, is_sonarr)
            }
            _ => None,
        };

        let Some((condition_type, pattern)) = mapped else {
            if spec.required {
                return Err(format!(
                    "Skipped TRaSH CF '{}': required specification '{}' could not be mapped",
                    cf.name, spec.name
                ));
            }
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
            condition_type,
            pattern,
            negate: spec.negate ^ except_lang,
            required: spec.required,
        });
    }

    Ok(SyncedCustomFormat {
        external_id: format!("trash:{}", cf.trash_id),
        name: cf.name.clone(),
        description: Some(format!("Synced from TRaSH Guides ({})", cf.trash_id)),
        include_when_renaming: cf.include_when_renaming,
        conditions,
        source: "trash".to_string(),
        trash_scores: cf.trash_scores.clone(),
    })
}

fn merge_tier_entry(
    order: &mut Vec<String>,
    allowed_map: &mut BTreeMap<String, QualityTierConfig>,
    canon: String,
    allowed: bool,
    min_mb_per_min: Option<f64>,
    max_mb_per_min: Option<f64>,
    group: Option<String>,
) {
    if let Some(existing) = allowed_map.get_mut(&canon) {
        let was_allowed = existing.allowed;
        existing.allowed |= allowed;
        if allowed && !was_allowed {
            if min_mb_per_min.is_some() {
                existing.min_mb_per_min = min_mb_per_min;
            }
            if max_mb_per_min.is_some() {
                existing.max_mb_per_min = max_mb_per_min;
            }
            if group.is_some() {
                existing.group = group;
            }
        } else {
            if existing.min_mb_per_min.is_none() {
                existing.min_mb_per_min = min_mb_per_min;
            }
            if existing.max_mb_per_min.is_none() {
                existing.max_mb_per_min = max_mb_per_min;
            }
            if existing.group.is_none() {
                existing.group = group;
            }
        }
    } else {
        order.push(canon.clone());
        allowed_map.insert(
            canon.clone(),
            QualityTierConfig {
                name: canon,
                allowed,
                min_mb_per_min,
                max_mb_per_min,
                group,
            },
        );
    }
}

pub(super) fn convert_profilarr_profile(
    prof: &ProfilarrQualityProfile,
    media_type: &str,
    is_sonarr: bool,
    external_id: &str,
    external_slug: Option<String>,
    name_to_ext_id: &BTreeMap<String, String>,
) -> SyncedQualityProfile {
    let mut order = Vec::new();
    let mut allowed_map: BTreeMap<String, QualityTierConfig> = BTreeMap::new();
    let mut group_to_best: BTreeMap<String, String> = BTreeMap::new();

    fn collect_profilarr_qualities(
        entries: &[ProfilarrQualityEntry],
        parent_allowed: bool,
        parent_group: Option<&str>,
        depth: usize,
        order: &mut Vec<String>,
        out: &mut BTreeMap<String, QualityTierConfig>,
        group_to_best: &mut BTreeMap<String, String>,
    ) {
        if depth >= MAX_QUALITY_NESTING_DEPTH {
            return;
        }
        for q in entries {
            let effective_allowed = parent_allowed && q.allowed;
            if q.qualities.is_empty() {
                if let Some(canon) = normalize_external_quality(&q.name) {
                    if effective_allowed && let Some(grp) = parent_group {
                        let key = grp.to_ascii_lowercase();
                        let new_rank = CANONICAL_QUALITIES
                            .iter()
                            .position(|c| c.eq_ignore_ascii_case(&canon))
                            .unwrap_or(usize::MAX);
                        let replace = group_to_best.get(&key).is_none_or(|prev| {
                            let prev_rank = CANONICAL_QUALITIES
                                .iter()
                                .position(|c| c.eq_ignore_ascii_case(prev))
                                .unwrap_or(usize::MAX);
                            new_rank < prev_rank
                        });
                        if replace {
                            group_to_best.insert(key, canon.clone());
                        }
                    }
                    let (sanitized_min, sanitized_max) =
                        sanitize_mb_per_min_bounds(q.min_mb_per_min, q.max_mb_per_min);
                    merge_tier_entry(
                        order,
                        out,
                        canon,
                        effective_allowed,
                        sanitized_min,
                        sanitized_max,
                        parent_group.map(str::to_string),
                    );
                }
            } else {
                let grp_name = q.name.trim();
                let next_group = if grp_name.is_empty() {
                    parent_group
                } else {
                    Some(grp_name)
                };
                collect_profilarr_qualities(
                    &q.qualities,
                    effective_allowed,
                    next_group,
                    depth + 1,
                    order,
                    out,
                    group_to_best,
                );
            }
        }
    }

    collect_profilarr_qualities(
        &prof.qualities,
        true,
        None,
        0,
        &mut order,
        &mut allowed_map,
        &mut group_to_best,
    );

    let tiers = build_ordered_tiers(&order, &allowed_map);
    let cutoff = prof
        .cutoff_quality
        .as_ref()
        .and_then(ProfilarrCutoff::as_name)
        .and_then(|c| {
            group_to_best
                .get(&c.trim().to_ascii_lowercase())
                .cloned()
                .or_else(|| normalize_external_quality(c))
        })
        .or_else(|| tiers.iter().find(|t| t.allowed).map(|t| t.name.clone()))
        .unwrap_or_else(|| "Bluray-1080p".to_string());

    let mut format_scores = BTreeMap::new();
    for entry in prof.effective_custom_formats(is_sonarr) {
        let lower = entry.name.to_ascii_lowercase();
        let key = name_to_ext_id
            .get(&lower)
            .cloned()
            .unwrap_or_else(|| format!("profilarr:{}", slugify(&entry.name)));
        format_scores.insert(key, entry.score);
    }

    SyncedQualityProfile {
        external_id: external_id.to_string(),
        external_slug,
        name: prof.name.clone(),
        media_type: media_type.to_string(),
        upgrade_allowed: prof.upgrade_allowed,
        cutoff_quality: cutoff,
        min_format_score: prof.min_format_score,
        cutoff_format_score: prof.cutoff_format_score,
        min_upgrade_increment: prof.min_upgrade_increment.max(1),
        qualities: tiers,
        format_scores,
        source: "profilarr".to_string(),
        trash_score_set: None,
        format_items: BTreeMap::new(),
    }
}

pub(super) fn convert_trash_profile(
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
                && let Some(&score) = map.get(score_set).or_else(|| map.get("default"))
            {
                format_scores.insert(key, score);
            }
        }
    }
    for (cf_name, score) in &prof.format_scores {
        if let Some(tid) = prof.format_items.get(cf_name) {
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

    SyncedQualityProfile {
        external_id: format!("trash:{}", prof.trash_id),
        external_slug,
        name: prof.name.clone(),
        media_type: media_type.to_string(),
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

fn build_ordered_tiers(
    order: &[String],
    map: &BTreeMap<String, QualityTierConfig>,
) -> Vec<QualityTierConfig> {
    let mut tiers = Vec::with_capacity(CANONICAL_QUALITIES.len());
    let mut seen = BTreeSet::new();

    for name in order {
        if let Some(cfg) = map.get(name)
            && seen.insert(cfg.name.to_ascii_lowercase())
        {
            tiers.push(cfg.clone());
        }
    }

    for &q in CANONICAL_QUALITIES {
        if seen.insert(q.to_ascii_lowercase()) {
            tiers.push(
                map.get(q).cloned().unwrap_or_else(|| QualityTierConfig {
                    name: q.to_string(),
                    allowed: false,
                    min_mb_per_min: None,
                    max_mb_per_min: None,
                    group: None,
                }),
            );
        }
    }
    tiers
}

/// Maps a TRaSH Guides / Arr specification implementation class name to Marquee's condition type.
pub fn map_trash_implementation(impl_name: &str) -> &'static str {
    match impl_name {
        "ReleaseGroupSpecification" => "release_group",
        "ResolutionSpecification" => "resolution",
        "SourceSpecification" => "source",
        "QualityModifierSpecification" => "quality_modifier",
        "EditionSpecification" => "edition",
        "LanguageSpecification" => "language",
        "IndexerFlagSpecification" => "indexer_flag",
        "SizeSpecification" => "size",
        _ => "release_title",
    }
}

/// Maps Radarr or Sonarr v3 numeric specification field values to canonical regex patterns.
///
/// Radarr and Sonarr use different integer enums for `SourceSpecification` and `LanguageSpecification`
/// IDs >= 26.
pub fn map_arr_numeric_field(
    impl_name: &str,
    n: &serde_json::Number,
    is_sonarr: bool,
) -> Option<String> {
    let v = n.as_i64()?;
    match impl_name {
        "ResolutionSpecification" => Some(format!("{v}p")),
        "SourceSpecification" => {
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
        "QualityModifierSpecification" => match v {
            1 => Some("REGIONAL".to_string()),
            2 => Some("SCREENER".to_string()),
            3 => Some("RAW-?HD".to_string()),
            4 => Some("BR-?DISK".to_string()),
            5 => Some("REMUX".to_string()),
            _ => None,
        },
        "LanguageSpecification" => match v {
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
                33 => Some("Portuguese".to_string()), // Portuguese (Brazil)
                34 => Some("Spanish".to_string()),    // Spanish (Latino)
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
                30 => Some("Portuguese".to_string()), // Portuguese (Brazil)
                31 => Some("Arabic".to_string()),
                32 => Some("Ukrainian".to_string()),
                33 => Some("Persian".to_string()),
                34 => Some("Bengali".to_string()),
                35 => Some("Slovak".to_string()),
                36 => Some("Latvian".to_string()),
                37 => Some("Spanish".to_string()), // Spanish (Latino)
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
        "IndexerFlagSpecification" => match v {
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
            _ => Some(v.to_string()),
        },
        _ => Some(v.to_string()),
    }
}

fn sanitize_mb_per_min_bounds(min: Option<f64>, max: Option<f64>) -> (Option<f64>, Option<f64>) {
    let clean_min = min.filter(|&v| v.is_finite() && v >= 0.0);
    let mut clean_max = max.filter(|&v| v.is_finite() && v >= 0.0);
    if let (Some(mn), Some(mx)) = (clean_min, clean_max)
        && mx < mn
    {
        clean_max = None;
    }
    (clean_min, clean_max)
}

fn resolve_trash_numeric_spec(
    impl_name: &str,
    n: &serde_json::Number,
    is_sonarr: bool,
) -> Option<(String, String)> {
    let v = n.as_i64()?;
    if impl_name == "SourceSpecification" {
        if is_sonarr && matches!(v, 2 | 7) {
            return map_arr_numeric_field(impl_name, n, is_sonarr)
                .map(|pat| ("quality_modifier".to_string(), pat));
        }
        if !is_sonarr {
            match v {
                3 => return Some(("release_title".to_string(), r"\b(?:TELECINE|TC)\b".to_string())),
                4 => return Some(("release_title".to_string(), r"\b(?:WORKPRINT|WP)\b".to_string())),
                _ => {}
            }
        }
    } else if impl_name == "QualityModifierSpecification" && v == 2 {
        return Some((
            "release_title".to_string(),
            r"\b(?:SCREENER|SCR|DVDSCR|BDSCR)\b".to_string(),
        ));
    }
    map_arr_numeric_field(impl_name, n, is_sonarr)
        .map(|pat| (map_trash_implementation(impl_name).to_string(), pat))
}

pub(super) fn decode_percent(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex_str, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(super) fn url_filename_stem(url: &str) -> String {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let raw_file = without_query.rsplit('/').next().unwrap_or("item");
    let stem = raw_file
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(raw_file);
    decode_percent(stem)
}

/// Extract a stable slug from a URL filename stem using `rsplit_once('.')` and `%XX` decoding.
pub fn slug_from_url(url: &str, fallback_name: &str) -> String {
    let stem = url_filename_stem(url);
    let slug = slugify(&stem);
    if slug.is_empty() {
        slugify(fallback_name)
    } else {
        slug
    }
}

pub fn slugify(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_dash = true;
    for c in input.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}
