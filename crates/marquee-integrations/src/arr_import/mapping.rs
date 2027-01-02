//! Pure, zero-I/O mappers converting live Sonarr/Radarr `/api/v3/*` DTOs into Marquee types.
//!
//! Owns Custom Format, Quality Profile, Delay/Release Profile, Naming/Media Management,
//! Media File provenance, folder path remapping, availability normalization, and Prowlarr
//! proxy-URL detection. Does *not* perform HTTP calls (`arr_import::mod`) or DB writes
//! (`marquee-core::arr_migration`).
//! Invariant: delegates CF spec conversion to `quality_sync::convert_arr_cf_specs` so live
//! migration and TRaSH sync share identical Radarr v5 / Sonarr v4 enum divergence rules.

use std::collections::{BTreeMap, BTreeSet};

use marquee_domain::naming::{ColonReplacement, MultiEpisodeStyle, token_reference};
use marquee_domain::quality::{
    CANONICAL_QUALITIES, FormatCondition, QualityTierConfig, normalize_external_quality,
    normalize_language_code_or_name,
};
use marquee_domain::{EpisodeTitleRequired, PropersRepacksPolicy};

use crate::indexers::is_prowlarr_proxy_url;
use crate::quality_sync::{ArrCfSpecInput, convert_arr_cf_specs};

use super::dto::{
    ArrConnectionSummary, ArrCustomFormat, ArrDelayProfile, ArrFileQuality, ArrMediaInfo,
    ArrMediaManagementConfig, ArrNamingConfig, ArrQualityDefinition, ArrQualityProfile,
    ArrQualityProfileItem, ArrReleaseProfile, ArrSourceKind,
};

/// Maximum regex byte length accepted by Marquee's CF validator (`4 KiB`).
const MAX_CF_REGEX_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedArrCustomFormat {
    pub source_id: i32,
    pub name: String,
    pub include_when_renaming: bool,
    pub conditions: Vec<FormatCondition>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MappedArrQualityProfile {
    pub source_id: i32,
    pub name: String,
    pub media_type: String,
    pub preferred_language: Option<String>,
    pub upgrade_allowed: bool,
    pub cutoff_quality: String,
    pub min_format_score: i32,
    pub cutoff_format_score: i32,
    pub min_upgrade_increment: i32,
    pub qualities: Vec<QualityTierConfig>,
    pub format_scores: BTreeMap<i32, i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedArrDelayProfile {
    pub source_id: i32,
    pub name: String,
    pub media_type: String,
    pub enable_usenet: bool,
    pub enable_torrent: bool,
    pub preferred_protocol: String,
    pub usenet_delay_mins: i32,
    pub torrent_delay_mins: i32,
    pub bypass_if_highest_quality: bool,
    pub bypass_if_above_cf_score: bool,
    pub min_cf_score: i32,
    pub order: i32,
    pub source_tag_ids: Vec<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedArrReleaseProfile {
    pub source_id: i32,
    pub name: String,
    pub enabled: bool,
    pub media_type: String,
    pub required: Vec<String>,
    pub ignored: Vec<String>,
    pub source_indexer_id: Option<i32>,
    pub source_tag_ids: Vec<i32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MappedArrNamingOverlay {
    pub rename_movies: Option<bool>,
    pub rename_episodes: Option<bool>,
    pub replace_illegal_characters: Option<bool>,
    pub colon_replacement: Option<ColonReplacement>,
    pub custom_colon_replacement: Option<String>,
    pub multi_episode_style: Option<MultiEpisodeStyle>,
    pub movie_folder_format: Option<String>,
    pub movie_file_format: Option<String>,
    pub series_folder_format: Option<String>,
    pub season_folder_format: Option<String>,
    pub specials_folder_format: Option<String>,
    pub standard_episode_format: Option<String>,
    pub daily_episode_format: Option<String>,
    pub anime_episode_format: Option<String>,
    pub use_hardlinks: Option<bool>,
    pub import_extra_files: Option<bool>,
    pub extra_file_extensions: Option<Vec<String>>,
    pub recycle_bin_path: Option<String>,
    pub recycle_bin_cleanup_days: Option<u32>,
    pub set_permissions: Option<bool>,
    pub chmod_folder: Option<String>,
    pub chmod_file: Option<String>,
    pub chown_group: Option<String>,
    pub create_empty_folders: Option<bool>,
    pub delete_empty_folders: Option<bool>,
    pub minimum_free_space_mb: Option<u64>,
    pub unmonitor_deleted_media: Option<bool>,
    pub availability_delay_days: Option<i32>,
    pub episode_title_required: Option<EpisodeTitleRequired>,
    pub propers_repacks_policy: Option<PropersRepacksPolicy>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedArrMediaFile {
    pub relative_path: String,
    pub size_bytes: i64,
    pub original_filename: Option<String>,
    pub release_group: Option<String>,
    pub quality_source: Option<String>,
    pub quality_tier: Option<String>,
    pub edition: Option<String>,
    pub custom_format_score: Option<i32>,
    pub indexer_flags: Vec<String>,
    pub revision: Option<String>,
    pub resolution: Option<String>,
    pub video_codec: Option<String>,
    pub hdr_format: Option<String>,
    pub audio_codec: Option<String>,
    pub audio_channels: Option<String>,
    pub audio_languages: Option<String>,
    pub subtitle_languages: Option<String>,
}

/// Converts a live `*arr` Custom Format into Marquee's condition model.
/// Returns `Err` only when a *required* specification cannot be represented or exceeds bounds.
pub fn map_arr_custom_format(
    cf: &ArrCustomFormat,
    kind: ArrSourceKind,
) -> Result<(MappedArrCustomFormat, Vec<String>), String> {
    let inputs: Vec<ArrCfSpecInput> = cf
        .specifications
        .iter()
        .map(|s| ArrCfSpecInput {
            name: s.name.clone(),
            implementation: s.implementation.clone(),
            negate: s.negate,
            required: s.required,
            fields: s.fields.into_map(),
        })
        .collect();
    let converted = convert_arr_cf_specs(&cf.name, &inputs, kind.is_sonarr());
    if let Some(reason) = converted.skipped_required {
        return Err(reason);
    }

    let mut warnings = converted.warnings;
    let mut conditions = Vec::with_capacity(converted.conditions.len());
    for cond in converted.conditions {
        if cond.pattern.len() > MAX_CF_REGEX_BYTES {
            let msg = format!(
                "CF '{}' spec '{}' pattern exceeds {MAX_CF_REGEX_BYTES} bytes ({} bytes)",
                cf.name,
                cond.name,
                cond.pattern.len()
            );
            if cond.required {
                return Err(format!("Skipped {msg}"));
            }
            warnings.push(format!("Skipped optional {msg}"));
            continue;
        }
        conditions.push(cond);
    }

    Ok((
        MappedArrCustomFormat {
            source_id: cf.id,
            name: cf.name.trim().to_string(),
            include_when_renaming: cf.include_custom_format_when_renaming,
            conditions,
        },
        warnings,
    ))
}

fn def_mb_limits(def: Option<&ArrQualityDefinition>) -> (Option<f64>, Option<f64>, Option<f64>) {
    let Some(d) = def else {
        return (None, None, None);
    };
    let min = d.min_size.filter(|&v| v.is_finite() && v > 0.0 && v < 1999.0);
    // `*arr` uses 0 or >= 1999 MB/min as the sentinel for "unlimited".
    let max = d
        .max_size
        .filter(|&v| v.is_finite() && v > 0.0 && v < 1999.0);
    let preferred = d
        .preferred_size
        .filter(|&v| v.is_finite() && v > 0.0 && v < 1999.0);
    (min, max, preferred)
}

fn is_collapsed_sd_tier(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().replace([' ', '_'], "-").as_str(),
        "dvd" | "sdtv" | "webdl-480p" | "web-dl-480p" | "webrip-480p" | "bluray-480p" | "576p"
    )
}

fn is_dropped_arr_tier(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().replace([' ', '_'], "-").as_str(),
        "br-disk" | "brdisk" | "raw-hd" | "rawhd" | "dvd-r" | "dvdr" | "regional" | "unknown"
    )
}

fn canonical_tier_rank(name: &str) -> usize {
    CANONICAL_QUALITIES
        .iter()
        .position(|q| q.eq_ignore_ascii_case(name))
        .unwrap_or(usize::MAX)
}

#[allow(clippy::too_many_arguments)]
fn merge_profile_tier(
    order: &mut Vec<String>,
    map: &mut BTreeMap<String, QualityTierConfig>,
    canon: String,
    allowed: bool,
    min_mb: Option<f64>,
    max_mb: Option<f64>,
    pref_mb: Option<f64>,
    group: Option<String>,
) {
    if let Some(existing) = map.get_mut(&canon) {
        let was_allowed = existing.allowed;
        existing.allowed |= allowed;
        if allowed && !was_allowed {
            if let Some(pos) = order.iter().position(|n| n == &canon) {
                order.remove(pos);
            }
            order.push(canon);
            // Replace bounds unconditionally so a previously disabled sub-tier never leaves
            // stale limits that invert `min_mb_per_min > max_mb_per_min`.
            existing.min_mb_per_min = min_mb;
            existing.max_mb_per_min = max_mb;
            existing.preferred_mb_per_min = pref_mb;
            if group.is_some() {
                existing.group = group;
            }
        } else if allowed && was_allowed {
            // Widen to the union of both allowed sub-tiers (None = unbounded).
            existing.min_mb_per_min = match (existing.min_mb_per_min, min_mb) {
                (Some(a), Some(b)) => Some(a.min(b)),
                _ => None,
            };
            existing.max_mb_per_min = match (existing.max_mb_per_min, max_mb) {
                (Some(a), Some(b)) => Some(a.max(b)),
                _ => None,
            };
            existing.preferred_mb_per_min = match (existing.preferred_mb_per_min, pref_mb) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            }
            .map(|p| {
                let mut v = p;
                if let Some(lo) = existing.min_mb_per_min {
                    v = v.max(lo);
                }
                if let Some(hi) = existing.max_mb_per_min {
                    v = v.min(hi);
                }
                v
            });
            if existing.group.is_none() {
                existing.group = group;
            }
        } else if !was_allowed {
            if existing.min_mb_per_min.is_none() {
                existing.min_mb_per_min = min_mb;
            }
            if existing.max_mb_per_min.is_none() {
                existing.max_mb_per_min = max_mb;
            }
            if existing.preferred_mb_per_min.is_none() {
                existing.preferred_mb_per_min = pref_mb;
            }
            if existing.group.is_none() {
                existing.group = group;
            }
        }
    } else {
        order.push(canon.clone());
        map.insert(
            canon.clone(),
            QualityTierConfig {
                name: canon,
                allowed,
                min_mb_per_min: min_mb,
                max_mb_per_min: max_mb,
                preferred_mb_per_min: pref_mb,
                group,
            },
        );
    }
}

/// Converts a live `*arr` Quality Profile plus Quality Definitions into a Marquee profile draft.
pub fn map_arr_quality_profile(
    profile: &ArrQualityProfile,
    defs: &[ArrQualityDefinition],
    kind: ArrSourceKind,
) -> (MappedArrQualityProfile, Vec<String>) {
    let mut warnings = Vec::new();
    let defs_by_id: BTreeMap<i32, &ArrQualityDefinition> =
        defs.iter().map(|d| (d.quality.id, d)).collect();

    let mut order: Vec<String> = Vec::new();
    let mut tiers_map: BTreeMap<String, QualityTierConfig> = BTreeMap::new();
    let mut cutoff_id_to_canon: BTreeMap<i32, String> = BTreeMap::new();
    let mut collapsed_sd = BTreeSet::new();
    let mut dropped_tiers = BTreeSet::new();

    let mut handle_leaf = |item: &ArrQualityProfileItem,
                           allowed: bool,
                           group: Option<String>,
                           order: &mut Vec<String>,
                           tiers_map: &mut BTreeMap<String, QualityTierConfig>,
                           cutoff_map: &mut BTreeMap<i32, String>|
     -> Option<String> {
        let qref = item.quality.as_ref()?;
        if is_dropped_arr_tier(&qref.name) {
            dropped_tiers.insert(qref.name.clone());
        } else if is_collapsed_sd_tier(&qref.name) {
            collapsed_sd.insert(qref.name.clone());
        }
        let canon = normalize_external_quality(&qref.name)?;
        let (min_mb, max_mb, pref_mb) = def_mb_limits(defs_by_id.get(&qref.id).copied());
        merge_profile_tier(
            order,
            tiers_map,
            canon.clone(),
            allowed,
            min_mb,
            max_mb,
            pref_mb,
            group,
        );
        if qref.id != 0 {
            cutoff_map.insert(qref.id, canon.clone());
        }
        Some(canon)
    };

    for item in &profile.items {
        if item.items.is_empty() {
            handle_leaf(
                item,
                item.allowed,
                None,
                &mut order,
                &mut tiers_map,
                &mut cutoff_id_to_canon,
            );
        } else {
            let group_name = item.name.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let group_opt = group_name.map(str::to_string);
            let mut best_in_group: Option<(usize, String)> = None;
            for sub in &item.items {
                if let Some(canon) = handle_leaf(
                    sub,
                    item.allowed,
                    group_opt.clone(),
                    &mut order,
                    &mut tiers_map,
                    &mut cutoff_id_to_canon,
                ) {
                    let rank = canonical_tier_rank(&canon);
                    if best_in_group.as_ref().is_none_or(|(r, _)| rank < *r) {
                        best_in_group = Some((rank, canon));
                    }
                }
            }
            if let (Some(gid), Some((_, best))) = (item.id, best_in_group) {
                cutoff_id_to_canon.insert(gid, best);
            }
        }
    }

    // Build ordered tier list reversing `*arr`'s lowest-to-highest order into Marquee's
    // highest-to-lowest rank order (index 0 = highest quality), then append any missing
    // canonical tiers disabled.
    let mut qualities = Vec::with_capacity(CANONICAL_QUALITIES.len());
    let mut seen = BTreeSet::new();
    for name in order.iter().rev() {
        if let Some(cfg) = tiers_map.get(name)
            && seen.insert(cfg.name.to_ascii_lowercase())
        {
            qualities.push(cfg.clone());
        }
    }
    for &q in CANONICAL_QUALITIES {
        if seen.insert(q.to_ascii_lowercase()) {
            qualities.push(QualityTierConfig {
                name: q.to_string(),
                allowed: false,
                min_mb_per_min: None,
                max_mb_per_min: None,
                preferred_mb_per_min: None,
                group: None,
            });
        }
    }

    if !collapsed_sd.is_empty() {
        let names: Vec<String> = collapsed_sd.into_iter().collect();
        warnings.push(format!(
            "Profile '{}': collapsed SD sub-tiers ({}) into Marquee's 'SD' tier",
            profile.name,
            names.join(", ")
        ));
    }
    if !dropped_tiers.is_empty() {
        let names: Vec<String> = dropped_tiers.into_iter().collect();
        warnings.push(format!(
            "Profile '{}': approximated or dropped non-canonical tiers ({})",
            profile.name,
            names.join(", ")
        ));
    }

    let cutoff_quality = cutoff_id_to_canon
        .get(&profile.cutoff)
        .cloned()
        .or_else(|| {
            warnings.push(format!(
                "Profile '{}': cutoff id {} could not be resolved; defaulted to first allowed tier",
                profile.name, profile.cutoff
            ));
            qualities.iter().find(|t| t.allowed).map(|t| t.name.clone())
        })
        .unwrap_or_else(|| "Bluray-1080p".to_string());

    let min_upgrade_increment = if profile.min_upgrade_format_score < 1 {
        warnings.push(format!(
            "Profile '{}': clamped minUpgradeFormatScore ({}) to 1",
            profile.name, profile.min_upgrade_format_score
        ));
        1
    } else {
        profile.min_upgrade_format_score
    };

    let preferred_language = profile.language.as_ref().and_then(|lang| {
        let raw = lang.name.trim();
        let low = raw.to_ascii_lowercase();
        if raw.is_empty() || low == "any" {
            return None;
        }
        if low == "original" {
            warnings.push(format!(
                "Profile '{}': top-level language 'Original' should be reviewed on imported targets",
                profile.name
            ));
            return Some("original".to_string());
        }
        let norm = normalize_language_code_or_name(raw)
            .unwrap_or(raw)
            .to_string();
        warnings.push(format!(
            "Profile '{}': Radarr/Sonarr profile language '{raw}' mapped to preferred_language='{norm}' on imported targets",
            profile.name
        ));
        Some(norm)
    });

    let mut format_scores = BTreeMap::new();
    for item in &profile.format_items {
        if item.format > 0 && item.score != 0 {
            format_scores.insert(item.format, item.score);
        }
    }

    (
        MappedArrQualityProfile {
            source_id: profile.id,
            name: profile.name.trim().to_string(),
            media_type: if kind.is_sonarr() {
                "series".to_string()
            } else {
                "movie".to_string()
            },
            preferred_language,
            upgrade_allowed: profile.upgrade_allowed,
            cutoff_quality,
            min_format_score: profile.min_format_score,
            cutoff_format_score: profile.cutoff_format_score,
            min_upgrade_increment,
            qualities,
            format_scores,
        },
        warnings,
    )
}

pub fn map_arr_delay_profile(dp: &ArrDelayProfile, kind: ArrSourceKind) -> MappedArrDelayProfile {
    let preferred_protocol = match dp.preferred_protocol.trim().to_ascii_lowercase().as_str() {
        "usenet" | "nzb" => "usenet".to_string(),
        "torrent" => "torrent".to_string(),
        _ => "none".to_string(),
    };
    let name = if dp.tags.is_empty() {
        format!("{} Default Delay", kind.display_name())
    } else {
        format!("{} Delay #{}", kind.display_name(), dp.id)
    };
    MappedArrDelayProfile {
        source_id: dp.id,
        name,
        media_type: if kind.is_sonarr() {
            "series".to_string()
        } else {
            "movie".to_string()
        },
        enable_usenet: dp.enable_usenet,
        enable_torrent: dp.enable_torrent,
        preferred_protocol,
        usenet_delay_mins: dp.usenet_delay.max(0),
        torrent_delay_mins: dp.torrent_delay.max(0),
        bypass_if_highest_quality: dp.bypass_if_highest_quality,
        bypass_if_above_cf_score: dp.bypass_if_above_custom_format_score,
        min_cf_score: dp.minimum_custom_format_score,
        order: dp.order,
        source_tag_ids: dp.tags.clone(),
    }
}

pub fn map_arr_release_profile(rp: &ArrReleaseProfile) -> (MappedArrReleaseProfile, Vec<String>) {
    let mut warnings = Vec::new();
    let name = rp
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Sonarr Release Profile #{}", rp.id));
    if !rp.preferred.is_empty() {
        warnings.push(format!(
            "Release Profile '{name}': skipped {} legacy Sonarr v3 preferred scored terms (use Custom Formats)",
            rp.preferred.len()
        ));
    }
    (
        MappedArrReleaseProfile {
            source_id: rp.id,
            name,
            enabled: rp.enabled,
            media_type: "series".to_string(),
            required: rp.required.clone(),
            ignored: rp.ignored.clone(),
            source_indexer_id: (rp.indexer_id > 0).then_some(rp.indexer_id),
            source_tag_ids: rp.tags.clone(),
        },
        warnings,
    )
}

fn map_colon_replacement(raw: &str) -> Option<ColonReplacement> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "0" | "delete" => Some(ColonReplacement::Delete),
        "1" | "dash" => Some(ColonReplacement::Dash),
        "2" | "spacedash" | "space_dash" => Some(ColonReplacement::SpaceDash),
        "3" | "spacedashspace" | "space_dash_space" => Some(ColonReplacement::SpaceDashSpace),
        "4" | "smart" => Some(ColonReplacement::Smart),
        "5" | "custom" => Some(ColonReplacement::Custom),
        _ => None,
    }
}

fn map_multi_episode_style(raw: &str) -> Option<MultiEpisodeStyle> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "0" | "extend" => Some(MultiEpisodeStyle::Extend),
        "1" | "duplicate" => Some(MultiEpisodeStyle::Duplicate),
        "2" | "repeat" => Some(MultiEpisodeStyle::Repeat),
        "3" | "scene" => Some(MultiEpisodeStyle::Scene),
        "4" | "range" => Some(MultiEpisodeStyle::Range),
        "5" | "prefixedrange" | "prefixed_range" => Some(MultiEpisodeStyle::PrefixedRange),
        _ => None,
    }
}

fn map_episode_title_required(raw: &str) -> Option<EpisodeTitleRequired> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "always" => Some(EpisodeTitleRequired::Always),
        "bulkseasonreleases" | "bulk_season_releases" => {
            Some(EpisodeTitleRequired::BulkSeasonReleases)
        }
        "never" => Some(EpisodeTitleRequired::Never),
        _ => None,
    }
}

fn map_propers_repacks_policy(raw: &str) -> Option<PropersRepacksPolicy> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "preferandupgrade" | "prefer_and_upgrade" => Some(PropersRepacksPolicy::PreferAndUpgrade),
        "donotupgrade" | "do_not_upgrade" => Some(PropersRepacksPolicy::DoNotUpgrade),
        "donotprefer" | "do_not_prefer" => Some(PropersRepacksPolicy::DoNotPrefer),
        _ => None,
    }
}

/// Checks a naming template for `{...}` tokens not present in Marquee's [`token_reference`]
/// and warns on multi-level `/` folder formats.
pub fn validate_arr_naming_template(
    field_name: &str,
    template: &str,
    is_folder: bool,
    warnings: &mut Vec<String>,
) {
    if is_folder && template.contains('/') {
        warnings.push(format!(
            "Naming '{field_name}' contains '/' (multi-level folder templates are flattened to one segment)"
        ));
    }

    let known_prefixes: BTreeSet<String> = token_reference()
        .into_iter()
        .filter_map(|doc| {
            let inner = doc.token.trim_start_matches('{').trim_end_matches('}');
            let base = inner.split([':', '-']).next()?.trim().to_ascii_lowercase();
            (!base.is_empty()).then_some(base)
        })
        .chain([
            "tmdb".to_string(),
            "imdb".to_string(),
            "tvdb".to_string(),
            "edition".to_string(),
            "custom formats".to_string(),
            "episode title".to_string(),
            "episode cleantitle".to_string(),
        ])
        .collect();

    let mut pos = 0;
    let bytes = template.as_bytes();
    while pos < bytes.len() {
        if bytes[pos] == b'{' {
            let start = pos + 1;
            let mut end = start;
            let mut nested = false;
            while end < bytes.len() && bytes[end] != b'}' {
                if bytes[end] == b'{' {
                    nested = true;
                    break;
                }
                end += 1;
            }
            if nested {
                pos = end;
                continue;
            }
            if end < bytes.len() {
                let raw = template[start..end].trim();
                let stripped = raw.trim_matches(|c: char| {
                    matches!(c, '(' | ')' | '[' | ']' | '-' | ' ' | '.' | '_')
                });
                let base = stripped
                    .split([':', '-'])
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                if !base.is_empty() && !known_prefixes.contains(&base) {
                    warnings.push(format!(
                        "Naming '{field_name}': unsupported token '{{{raw}}}' may render empty"
                    ));
                }
                pos = end + 1;
                continue;
            }
        }
        pos += 1;
    }
}

pub fn map_arr_naming_and_management(
    naming: Option<&ArrNamingConfig>,
    mgmt: Option<&ArrMediaManagementConfig>,
    kind: ArrSourceKind,
) -> (MappedArrNamingOverlay, Vec<String>) {
    let mut overlay = MappedArrNamingOverlay::default();
    let mut warnings = Vec::new();

    if let Some(n) = naming {
        overlay.replace_illegal_characters = n.replace_illegal_characters;
        if let Some(raw) = n.colon_replacement_format.as_deref() {
            overlay.colon_replacement = map_colon_replacement(raw);
            if overlay.colon_replacement.is_none() {
                warnings.push(format!("Unrecognized colonReplacementFormat '{raw}'"));
            }
        }
        if let Some(custom) = n.custom_colon_replacement_format.as_deref()
            && !custom.is_empty()
        {
            overlay.custom_colon_replacement = Some(custom.to_string());
        }
        if let Some(raw) = n.multi_episode_style.as_deref() {
            overlay.multi_episode_style = map_multi_episode_style(raw);
        }

        if kind.is_sonarr() {
            overlay.rename_episodes = n.rename_episodes;
            for (field, val, is_folder) in [
                ("series_folder_format", &n.series_folder_format, true),
                ("season_folder_format", &n.season_folder_format, true),
                ("specials_folder_format", &n.specials_folder_format, true),
                ("standard_episode_format", &n.standard_episode_format, false),
                ("daily_episode_format", &n.daily_episode_format, false),
                ("anime_episode_format", &n.anime_episode_format, false),
            ] {
                if let Some(tpl) = val.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    validate_arr_naming_template(field, tpl, is_folder, &mut warnings);
                    match field {
                        "series_folder_format" => overlay.series_folder_format = Some(tpl.to_string()),
                        "season_folder_format" => overlay.season_folder_format = Some(tpl.to_string()),
                        "specials_folder_format" => overlay.specials_folder_format = Some(tpl.to_string()),
                        "standard_episode_format" => overlay.standard_episode_format = Some(tpl.to_string()),
                        "daily_episode_format" => overlay.daily_episode_format = Some(tpl.to_string()),
                        "anime_episode_format" => overlay.anime_episode_format = Some(tpl.to_string()),
                        _ => {}
                    }
                }
            }
        } else {
            overlay.rename_movies = n.rename_movies;
            if let Some(tpl) = n
                .movie_folder_format
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                validate_arr_naming_template("movie_folder_format", tpl, true, &mut warnings);
                overlay.movie_folder_format = Some(tpl.to_string());
            }
            if let Some(tpl) = n
                .standard_movie_format
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                validate_arr_naming_template("movie_file_format", tpl, false, &mut warnings);
                overlay.movie_file_format = Some(tpl.to_string());
            }
        }
    }

    if let Some(m) = mgmt {
        overlay.use_hardlinks = m.copy_using_hardlinks;
        overlay.import_extra_files = m.import_extra_files;
        if let Some(exts) = m.extra_file_extensions.as_deref() {
            let parsed: Vec<String> = exts
                .split(',')
                .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
            if !parsed.is_empty() {
                overlay.extra_file_extensions = Some(parsed);
            }
        }
        if let Some(rb) = m.recycle_bin.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            overlay.recycle_bin_path = Some(rb.to_string());
        }
        overlay.recycle_bin_cleanup_days = m.recycle_bin_cleanup_days;
        overlay.set_permissions = m.set_permissions_linux;
        overlay.chmod_folder = m
            .chmod_folder
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        overlay.chmod_file = m
            .chmod_file
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        overlay.chown_group = m
            .chown_group
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        overlay.create_empty_folders = if kind.is_sonarr() {
            m.create_empty_series_folders
        } else {
            m.create_empty_movie_folders
        };
        overlay.delete_empty_folders = m.delete_empty_folders;
        overlay.minimum_free_space_mb = m.minimum_free_space_when_importing;
        overlay.unmonitor_deleted_media = if kind.is_sonarr() {
            m.unmonitor_previous_episodes
        } else {
            m.unmonitor_previous_movies
        };
        overlay.availability_delay_days = m.availability_delay;
        if let Some(raw) = m.episode_title_required.as_deref() {
            overlay.episode_title_required = map_episode_title_required(raw);
        }
        if let Some(raw) = m.download_propers_and_repacks.as_deref() {
            overlay.propers_repacks_policy = map_propers_repacks_policy(raw);
        }
    }

    (overlay, warnings)
}

fn path_basename(path: &str) -> Option<&str> {
    path.rsplit(['/', '\\'])
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn non_empty_opt(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn normalize_resolution(mi: Option<&ArrMediaInfo>, q: &ArrFileQuality) -> Option<String> {
    if let Some(res) = mi.and_then(|m| m.resolution.as_deref()).map(str::trim)
        && let Some((_, h)) = res.split_once('x')
        && let Ok(height) = h.trim().parse::<u32>()
    {
        return Some(if height >= 2000 {
            "2160p".to_string()
        } else if height >= 1000 {
            "1080p".to_string()
        } else if height >= 700 {
            "720p".to_string()
        } else {
            "480p".to_string()
        });
    }
    q.quality
        .resolution
        .filter(|&r| r > 0)
        .map(|r| format!("{r}p"))
}

#[allow(clippy::too_many_arguments)]
pub fn map_arr_media_file_fields(
    relative_path: &str,
    size_bytes: i64,
    scene_name: Option<&str>,
    original_file_path: Option<&str>,
    release_group: Option<&str>,
    edition: Option<&str>,
    quality: &ArrFileQuality,
    custom_format_score: Option<i32>,
    indexer_flags: &[String],
    media_info: Option<&ArrMediaInfo>,
) -> MappedArrMediaFile {
    let original_filename = non_empty_opt(scene_name)
        .or_else(|| original_file_path.and_then(path_basename).map(str::to_string))
        .or_else(|| path_basename(relative_path).map(str::to_string));

    let revision = quality.revision.as_ref().and_then(|rev| {
        if rev.is_repack {
            Some("repack".to_string())
        } else if rev.version >= 2 {
            Some("proper".to_string())
        } else {
            None
        }
    });

    let quality_tier = normalize_external_quality(&quality.quality.name);
    let quality_source = non_empty_opt(quality.quality.source.as_deref());
    let hdr_format = media_info
        .and_then(|m| {
            non_empty_opt(m.video_dynamic_range_type.as_deref())
                .or_else(|| non_empty_opt(m.video_dynamic_range.as_deref()))
        });
    let audio_channels = media_info
        .and_then(|m| m.audio_channels)
        .filter(|&c| c.is_finite() && c > 0.0)
        .map(|c| format!("{c:.1}"));

    MappedArrMediaFile {
        relative_path: validate_arr_relative_path(relative_path).unwrap_or_default(),
        size_bytes: size_bytes.max(0),
        original_filename,
        release_group: non_empty_opt(release_group),
        quality_source,
        quality_tier,
        edition: non_empty_opt(edition),
        custom_format_score,
        indexer_flags: indexer_flags.to_vec(),
        revision,
        resolution: normalize_resolution(media_info, quality),
        video_codec: media_info.and_then(|m| non_empty_opt(m.video_codec.as_deref())),
        hdr_format,
        audio_codec: media_info.and_then(|m| non_empty_opt(m.audio_codec.as_deref())),
        audio_channels,
        audio_languages: media_info.and_then(|m| non_empty_opt(m.audio_languages.as_deref())),
        subtitle_languages: media_info.and_then(|m| non_empty_opt(m.subtitles.as_deref())),
    }
}

/// Validates and normalizes a relative media file path from `*arr` (`movieFile.relativePath`
/// or `episodeFile.relativePath`), rejecting traversal (`..`), drive prefixes, control chars,
/// and empty paths.
pub fn validate_arr_relative_path(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("relative path contains control characters".to_string());
    }
    let norm = raw.trim().replace('\\', "/");
    let stripped = norm.trim_start_matches('/');
    if stripped.is_empty() {
        return Err("relative path is empty".to_string());
    }
    if stripped.len() >= 2
        && stripped.as_bytes()[0].is_ascii_alphabetic()
        && stripped.as_bytes()[1] == b':'
    {
        return Err("relative path must not contain a Windows drive prefix".to_string());
    }
    let mut comps = Vec::new();
    for seg in stripped.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err("relative path contains '..' traversal".to_string());
        }
        comps.push(seg);
    }
    if comps.is_empty() {
        return Err("relative path is empty".to_string());
    }
    Ok(comps.join("/"))
}

fn split_normalized_components(path: &str) -> Result<(bool, String, Vec<String>), String> {
    let norm = path.trim().replace('\\', "/");
    if norm.is_empty() {
        return Err("path is empty".to_string());
    }
    let (case_insensitive, root_tag, rest) = if let Some(after) = norm.strip_prefix("//") {
        let mut parts = after.splitn(3, '/');
        let host = parts.next().unwrap_or("");
        let share = parts.next().unwrap_or("");
        if host.is_empty() || share.is_empty() {
            return Err("incomplete UNC path".to_string());
        }
        (
            true,
            format!("//{}/{}", host.to_ascii_lowercase(), share.to_ascii_lowercase()),
            parts.next().unwrap_or(""),
        )
    } else if let Some(after) = norm.strip_prefix('/') {
        (false, "/".to_string(), after)
    } else if norm.len() >= 2 && norm.as_bytes()[0].is_ascii_alphabetic() && norm.as_bytes()[1] == b':' {
        let drive = norm[..2].to_ascii_lowercase();
        let after = norm[2..]
            .strip_prefix('/')
            .ok_or_else(|| "drive-relative path is not allowed".to_string())?;
        (true, drive, after)
    } else {
        (false, String::new(), norm.as_str())
    };

    let mut comps = Vec::new();
    for seg in rest.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err("path contains '..' traversal".to_string());
        }
        comps.push(seg.to_string());
    }
    Ok((case_insensitive, root_tag, comps))
}

fn strip_component_prefix(
    item_tag: &str,
    item_comps: &[String],
    root_tag: &str,
    root_comps: &[String],
    case_insensitive: bool,
) -> Option<Vec<String>> {
    if item_tag != root_tag || item_comps.len() <= root_comps.len() {
        return None;
    }
    let matches = root_comps.iter().zip(item_comps.iter()).all(|(r, c)| {
        if case_insensitive {
            r.eq_ignore_ascii_case(c)
        } else {
            r == c
        }
    });
    matches.then(|| item_comps[root_comps.len()..].to_vec())
}

/// Remaps a source `*arr` item path onto a relative `folder_path` inside `target_root`,
/// optionally applying a Docker/NAS mount prefix rewrite (`prefix_from` -> `prefix_to`).
pub fn remap_arr_folder_path(
    source_item_path: &str,
    source_root: &str,
    target_root: &str,
    prefix_from: Option<&str>,
    prefix_to: Option<&str>,
) -> Result<String, String> {
    let (item_ci, item_tag, item_comps) = split_normalized_components(source_item_path)?;
    let (src_ci, src_tag, src_comps) = split_normalized_components(source_root)?;
    let (tgt_ci, tgt_tag, tgt_comps) = split_normalized_components(target_root)?;

    let ci = item_ci || src_ci;
    let rel_comps = if let (Some(pf), Some(pt)) = (
        prefix_from.map(str::trim).filter(|s| !s.is_empty()),
        prefix_to.map(str::trim).filter(|s| !s.is_empty()),
    ) {
        let (pf_ci, pf_tag, pf_comps) = split_normalized_components(pf)?;
        let (_, pt_tag, mut pt_comps) = split_normalized_components(pt)?;
        if let Some(tail) = strip_component_prefix(&item_tag, &item_comps, &pf_tag, &pf_comps, item_ci || pf_ci) {
            pt_comps.extend(tail);
            strip_component_prefix(&pt_tag, &pt_comps, &tgt_tag, &tgt_comps, tgt_ci).or_else(|| {
                strip_component_prefix(&item_tag, &item_comps, &src_tag, &src_comps, ci)
            })
        } else {
            strip_component_prefix(&item_tag, &item_comps, &src_tag, &src_comps, ci)
        }
    } else {
        strip_component_prefix(&item_tag, &item_comps, &src_tag, &src_comps, ci)
    };

    let rel = rel_comps.ok_or_else(|| {
        format!("Item path '{source_item_path}' is not inside source root '{source_root}'")
    })?;
    if rel.is_empty() {
        return Err(format!(
            "Item path '{source_item_path}' resolves to an empty folder_path"
        ));
    }
    Ok(rel.join("/"))
}

/// Normalizes Radarr `minimumAvailability` values (`tba`/`preDB` -> `announced`).
pub fn normalize_arr_minimum_availability(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "tba" | "predb" | "announced" => "announced",
        "incinemas" | "in_cinemas" => "in_cinemas",
        "released" => "released",
        _ => "released",
    }
}

/// Counts indexers managed by Prowlarr (proxy URL pattern or `(Prowlarr)` naming convention).
pub fn count_prowlarr_managed_indexers(indexers: &[ArrConnectionSummary]) -> usize {
    indexers
        .iter()
        .filter(|idx| {
            let name_match = idx.name.to_ascii_lowercase().contains("(prowlarr)");
            let url_match = idx.fields.get_str("baseUrl").is_some_and(|raw| {
                // Match any `{scheme}://{host[:port]}/{digits}/api` proxy form regardless of base URL.
                if let Some(pos) = raw.find("://") {
                    let after_scheme = &raw[pos + 3..];
                    if let Some(slash) = after_scheme.find('/') {
                        let base = &raw[..pos + 3 + slash];
                        return is_prowlarr_proxy_url(raw, base);
                    }
                }
                false
            });
            name_match || url_match
        })
        .count()
}
