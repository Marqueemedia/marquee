//! Pure Profilarr/Dictionarry (YAML) Custom Format and Quality Profile schema converters.
//!
//! Owns `convert_profilarr_cf`, `convert_profilarr_profile`, and Profilarr source/modifier
//! normalization helpers. Does *not* own TRaSH Guides JSON mapping (`mapper::trash`) or HTTP/DB I/O.

use std::collections::BTreeMap;

use marquee_domain::quality::{
    CANONICAL_QUALITIES, FormatCondition, QualityTierConfig, normalize_external_quality,
};

use super::{build_ordered_tiers, merge_tier_entry, sanitize_mb_per_min_bounds, slugify};
use crate::quality_sync::sync::MAX_QUALITY_NESTING_DEPTH;
use crate::quality_sync::sync::dto::{
    ProfilarrCustomFormat, ProfilarrCutoff, ProfilarrQualityEntry, ProfilarrQualityProfile,
    SyncedCustomFormat, SyncedQualityProfile,
};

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

pub(in crate::quality_sync::sync) fn convert_profilarr_cf(
    cf: &ProfilarrCustomFormat,
    external_id: &str,
    regex_patterns: &std::collections::HashMap<String, String>,
) -> std::result::Result<SyncedCustomFormat, String> {
    let mut conditions = Vec::with_capacity(cf.conditions.len());
    for c in &cf.conditions {
        // Resolve Profilarr `regex_patterns/*.yml` logical references first when present,
        // falling back to inline `regex` / `pattern`.
        let raw_pat = c
            .pattern
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let resolved_ref = raw_pat.and_then(|name| regex_patterns.get(&name.to_ascii_lowercase()));
        let fallback_pat = resolved_ref
            .map(String::as_str)
            .or_else(|| c.regex.as_deref().map(str::trim).filter(|s| !s.is_empty()))
            .or(raw_pat);

        let type_lower = c.cond_type.trim().to_ascii_lowercase();
        let resolved: Option<(String, String, bool)> = match type_lower.as_str() {
            "size" => {
                let min = c.min.filter(|&v| v.is_finite() && v >= 0.0);
                let max = c.max.filter(|&v| v.is_finite() && v >= 0.0);
                if min.is_some() || max.is_some() {
                    let min_v = min.unwrap_or(0.0);
                    let pat = match max {
                        Some(max_v) if max_v > 0.0 && max_v >= min_v => format!("{min_v}..{max_v}"),
                        Some(max_v) if max_v > 0.0 && max_v < min_v => {
                            if c.required {
                                return Err(format!(
                                    "Skipped Profilarr CF '{}': required size condition '{}' has inverted bounds ({min_v}..{max_v})",
                                    cf.name, c.name
                                ));
                            }
                            continue;
                        }
                        _ => format!("{min_v}.."),
                    };
                    Some(("size".to_string(), pat, c.negate))
                } else {
                    fallback_pat.map(|p| ("size".to_string(), p.to_string(), c.negate))
                }
            }
            "year" => {
                let min = c.min.filter(|&v| v.is_finite()).map(|v| v as i64);
                let max = c.max.filter(|&v| v.is_finite()).map(|v| v as i64);
                if min.is_some() || max.is_some() {
                    let pat = match (min, max) {
                        (Some(a), Some(b)) if b >= a => format!("{a}..{b}"),
                        (Some(a), Some(b)) => {
                            if c.required {
                                return Err(format!(
                                    "Skipped Profilarr CF '{}': required year condition '{}' has inverted bounds ({a}..{b})",
                                    cf.name, c.name
                                ));
                            }
                            continue;
                        }
                        (Some(a), None) => format!("{a}.."),
                        (None, Some(b)) => format!("..{b}"),
                        (None, None) => unreachable!(),
                    };
                    Some(("year".to_string(), pat, c.negate))
                } else {
                    fallback_pat.map(|p| ("year".to_string(), p.to_string(), c.negate))
                }
            }
            "release_type" => {
                let rt = c
                    .release_type
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or(fallback_pat);
                rt.map(|p| ("release_type".to_string(), p.to_string(), c.negate))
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
                // Mirror TRaSH semantics: `exceptLanguage: true` emits `language_except`
                // without XORing `negate`.
                lang.map(|p| {
                    let ct = if c.except_language {
                        "language_except"
                    } else {
                        "language"
                    };
                    (ct.to_string(), p.to_string(), c.negate)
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

pub(in crate::quality_sync::sync) fn convert_profilarr_profile(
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
        language: prof.language.as_ref().and_then(|l| l.normalized()),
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
