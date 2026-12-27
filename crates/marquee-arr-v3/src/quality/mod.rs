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

use marquee_domain::quality::CANONICAL_QUALITIES;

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
