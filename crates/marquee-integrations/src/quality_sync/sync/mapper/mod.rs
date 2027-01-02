//! Shared schema mapping helpers and re-exports for TRaSH Guides (JSON) and Profilarr (YAML).
//!
//! Owns common tier-merging/ordering helpers, URL slug/percent-decoding helpers, and re-exports
//! of provider-specific converters (`mapper::trash`, `mapper::profilarr`). Does *not* perform
//! HTTP or DB I/O (`sync::fetch`, `marquee-core`).

mod profilarr;
mod trash;

use std::collections::{BTreeMap, BTreeSet};

use marquee_domain::quality::{CANONICAL_QUALITIES, QualityTierConfig};

pub(super) use self::profilarr::{convert_profilarr_cf, convert_profilarr_profile};
pub(super) use self::trash::{convert_trash_cf, convert_trash_profile};
pub(crate) use self::trash::{ArrCfSpecInput, convert_arr_cf_specs};
pub use self::trash::{map_arr_numeric_field, map_trash_implementation};

pub(super) fn is_sonarr_media_type(media_type: &str) -> bool {
    matches!(
        media_type.trim().to_ascii_lowercase().as_str(),
        "tv" | "series" | "anime"
    )
}

pub(super) fn merge_tier_entry(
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
            // Reposition tier when promoted from an earlier disallowed alias (e.g. `BR-DISK` ->
            // `Bluray-1080p`, `Raw-HD` -> `HDTV-1080p`) so disallowed aliases never outrank
            // `Remux-1080p` or split contiguous quality groups.
            if let Some(pos) = order.iter().position(|n| n == &canon) {
                order.remove(pos);
            }
            order.push(canon);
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
                preferred_mb_per_min: None,
                group,
            },
        );
    }
}

pub(super) fn build_ordered_tiers(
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
                    preferred_mb_per_min: None,
                    group: None,
                }),
            );
        }
    }
    tiers
}

pub(super) fn sanitize_mb_per_min_bounds(
    min: Option<f64>,
    max: Option<f64>,
) -> (Option<f64>, Option<f64>) {
    let clean_min = min.filter(|&v| v.is_finite() && v >= 0.0);
    let mut clean_max = max.filter(|&v| v.is_finite() && v >= 0.0);
    if let (Some(mn), Some(mx)) = (clean_min, clean_max)
        && mx < mn
    {
        clean_max = None;
    }
    (clean_min, clean_max)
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
    // Non-ASCII names produce an empty ASCII slug; emit a deterministic FNV-1a hex suffix so
    // distinct pasted/synced non-ASCII entries never collide on `"profilarr:"`.
    if out.is_empty() {
        let trimmed = input.trim();
        if !trimmed.is_empty() {
            let mut hash: u64 = 0xcbf29ce484222325;
            for b in trimmed.to_lowercase().bytes() {
                hash ^= u64::from(b);
                hash = hash.wrapping_mul(0x100000001b3);
            }
            return format!("u-{hash:016x}");
        }
    }
    out
}
