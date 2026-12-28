//! Arr v3 quality bridge (`/qualityprofile`, `/customformat`, `/qualitydefinition`, `/delayprofile`, `/releaseprofile`).
//!
//! Owns mapping between `CANONICAL_QUALITIES` and stable Radarr/Sonarr numeric quality IDs/JSON
//! objects (`canonical_quality_id`, `quality_object_json`) and re-exports `quality/*` handlers.
//! Does *not* own quality scoring or persistence (`marquee-domain::quality`, `marquee-core::quality`).
//! Invariant: pure DTO compatibility layer; zero direct SeaORM queries.

mod custom_formats;
mod definitions;
mod delay_release;
mod profiles;

use serde_json::{Value, json};

use marquee_core::MediaFileView;
use marquee_domain::parser::{ParsedRelease, is_suspect_release_group, parse_release_name};
use marquee_domain::quality::{
    CANONICAL_QUALITIES, CompiledRuleset, MatchedFormat, ScoreContext,
    matches_custom_format_with_context,
};

pub(super) const MAX_QUALITIES: usize = 64;
pub(super) const MAX_FORMAT_SCORES: usize = 500;
pub(super) const MAX_CONDITIONS: usize = 64;
pub(super) const MAX_TAG_IDS: usize = 128;
pub(super) const MAX_RELEASE_TERMS: usize = 128;

pub use custom_formats::{
    create_custom_format, custom_format_schema, delete_custom_format, get_custom_format,
    list_custom_formats, update_custom_format,
};
pub(crate) use custom_formats::indexer_flag_name_to_id;
pub use definitions::{
    bulk_update_quality_definitions, get_quality_definition, list_quality_definitions,
    update_quality_definition,
};
pub use delay_release::{
    create_delay_profile, create_release_profile, delete_delay_profile, delete_release_profile,
    get_delay_profile, get_release_profile, list_delay_profiles, list_release_profiles,
    update_delay_profile, update_release_profile,
};
pub use profiles::{
    create_quality_profile, delete_quality_profile, get_quality_profile, list_quality_profiles,
    quality_profile_schema, update_quality_profile,
};

/// Map canonical Marquee quality tier name to a stable Radarr/Sonarr v3 integer quality ID.
/// Unknown or unmapped qualities map to `0` (matching Arr's `Unknown` quality ID).
pub fn canonical_quality_id(canonical: &str) -> i32 {
    if canonical.eq_ignore_ascii_case("unknown") || canonical.trim().is_empty() {
        return 0;
    }
    CANONICAL_QUALITIES
        .iter()
        .position(|q| q.eq_ignore_ascii_case(canonical))
        .map(|i| (i + 1) as i32)
        .unwrap_or(0)
}

pub fn quality_name_from_arr_id(id: i32) -> Option<&'static str> {
    if id >= 1 {
        CANONICAL_QUALITIES.get((id - 1) as usize).copied()
    } else {
        None
    }
}

pub(crate) fn quality_object_json(canonical: &str) -> Value {
    let resolution = if canonical.contains("2160p") {
        2160
    } else if canonical.contains("1080p") {
        1080
    } else if canonical.contains("720p") {
        720
    } else if canonical.eq_ignore_ascii_case("unknown") || canonical.trim().is_empty() {
        0
    } else {
        480
    };
    let source = if canonical.starts_with("Remux") || canonical.starts_with("Bluray") {
        "bluray"
    } else if canonical.starts_with("WEBDL") {
        "web"
    } else if canonical.starts_with("WEBRip") {
        "webRip"
    } else if canonical.starts_with("HDTV") {
        "television"
    } else {
        "unknown"
    };
    let modifier = if canonical.starts_with("Remux") {
        "remux"
    } else {
        "none"
    };
    json!({
        "id": canonical_quality_id(canonical),
        "name": canonical,
        "source": source,
        "resolution": resolution,
        "modifier": modifier,
    })
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in bytes {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Formats `MatchedFormat` entries into Arr v3 `{ "id": <i64>, "name": <String> }` objects.
/// Synthetic non-numeric IDs (`"seadex:best"`, `"seadex:alt"`, Simple Mode rules) map to a
/// deterministic positive `i32`-safe range so clients never receive string IDs.
pub(crate) fn format_matched_cfs_arr(matched: &[MatchedFormat]) -> Vec<Value> {
    matched
        .iter()
        .map(|f| {
            let num_id = f
                .id
                .parse::<i64>()
                .unwrap_or_else(|_| 100_000_000 + (fnv1a_64(f.id.as_bytes()) % 100_000_000) as i64);
            json!({ "id": num_id, "name": f.name })
        })
        .collect()
}

pub(crate) fn arr_custom_formats_for_parsed(
    raw_title: &str,
    parsed: &ParsedRelease,
    ctx: &ScoreContext<'_>,
    ruleset: Option<&CompiledRuleset>,
) -> Vec<Value> {
    let Some(ruleset) = ruleset else {
        return Vec::new();
    };
    ruleset
        .custom_formats
        .iter()
        .filter(|ccf| matches_custom_format_with_context(raw_title, parsed, ccf, ctx))
        .map(|ccf| json!({ "id": ccf.format.id.as_i64(), "name": ccf.format.name }))
        .collect()
}

pub(crate) fn arr_custom_formats_for_title(
    raw_title: &str,
    ruleset: Option<&CompiledRuleset>,
) -> Vec<Value> {
    let Some(ruleset) = ruleset else {
        return Vec::new();
    };
    let parsed = parse_release_name(raw_title);
    arr_custom_formats_for_parsed(raw_title, &parsed, &ScoreContext::default(), Some(ruleset))
}

pub(crate) fn arr_custom_formats_for_file(
    file: &MediaFileView,
    original_language: Option<&str>,
    ruleset: Option<&CompiledRuleset>,
) -> Vec<Value> {
    let Some(ruleset) = ruleset else {
        return Vec::new();
    };
    let title = file
        .original_filename
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(file.relative_path.as_str());
    let mut parsed = parse_release_name(title);
    if parsed.resolution.is_none()
        && let Some(ref res) = file.resolution
    {
        parsed.resolution = Some(res.clone());
    }
    if parsed.video_codec.is_none()
        && let Some(ref vc) = file.video_codec
    {
        parsed.video_codec = Some(vc.clone());
    }
    if parsed.hdr_format.is_none()
        && let Some(ref hdr) = file.hdr_format
    {
        parsed.hdr_format = Some(hdr.clone());
    }
    if parsed.audio_codec.is_none()
        && let Some(ref ac) = file.audio_codec
    {
        parsed.audio_codec = Some(ac.clone());
    }
    if parsed.audio_channels.is_none()
        && let Some(ref ch) = file.audio_channels
    {
        parsed.audio_channels = Some(ch.clone());
    }
    if parsed.release_group.is_none()
        && let Some(ref rg) = file.release_group
        && !is_suspect_release_group(
            rg,
            parsed.video_codec.as_deref(),
            parsed.audio_codec.as_deref(),
            parsed.resolution.as_deref(),
        )
    {
        parsed.release_group = Some(rg.clone());
    }
    if parsed.edition.is_none()
        && let Some(ref ed) = file.edition
    {
        parsed.edition = Some(ed.clone());
    }
    let ctx = ScoreContext {
        size_bytes: Some(file.size_bytes.max(0) as u64),
        indexer_flags: &file.indexer_flags,
        original_language,
        ..Default::default()
    };
    arr_custom_formats_for_parsed(title, &parsed, &ctx, Some(ruleset))
}

#[cfg(test)]
mod tests {
    use super::*;
    use marquee_domain::CustomFormatId;
    use marquee_domain::quality::{CustomFormat, FormatCondition};

    #[test]
    fn format_matched_cfs_arr_always_emits_numeric_ids() {
        let matched = vec![
            MatchedFormat {
                id: "42".to_string(),
                name: "Remux Tier 01".to_string(),
                score: 1000,
            },
            MatchedFormat {
                id: "seadex:best".to_string(),
                name: "SeaDex Best".to_string(),
                score: 3000,
            },
        ];
        let out = format_matched_cfs_arr(&matched);
        assert_eq!(out[0]["id"].as_i64(), Some(42));
        assert_eq!(out[0]["name"], "Remux Tier 01");
        let syn_id = out[1]["id"].as_i64().expect("synthetic ID must be integer");
        assert!((100_000_000..200_000_000).contains(&syn_id));
        assert_eq!(out[1]["name"], "SeaDex Best");
        // Deterministic across invocations.
        assert_eq!(format_matched_cfs_arr(&matched)[1]["id"], out[1]["id"]);
    }

    #[test]
    fn arr_custom_formats_for_title_matches_compiled_ruleset() {
        let cf = CustomFormat {
            id: CustomFormatId::new(7),
            name: "DV HDR".to_string(),
            description: None,
            category: "HDR".to_string(),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "DV".to_string(),
                condition_type: "release_title".to_string(),
                pattern: r"\bDV\b".to_string(),
                negate: false,
                required: true,
            }],
            source: "custom".to_string(),
            external_id: None,
        };
        let ruleset = CompiledRuleset::from_custom_formats(&[cf]);
        let hit = arr_custom_formats_for_title("Movie.2024.2160p.DV.HDR10.WEB-DL-GRP", Some(&ruleset));
        assert_eq!(hit, vec![json!({ "id": 7, "name": "DV HDR" })]);
        let miss = arr_custom_formats_for_title("Movie.2024.1080p.WEB-DL-GRP", Some(&ruleset));
        assert!(miss.is_empty());
    }
}
