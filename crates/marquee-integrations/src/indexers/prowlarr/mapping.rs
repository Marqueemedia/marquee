//! Pure field-extraction, category-flattening, URL-validation, and tag helpers for Prowlarr.
//!
//! Owns `is_prowlarr_proxy_url`, `indexer_matches_tags`, `field_i32`, `flatten_caps_categories`,
//! and `validate_http_url_no_creds`. Does *not* perform HTTP calls (`prowlarr::mod`).
//! Invariant: validates all HTTP URLs via `validate_base_url` without embedded credentials.

use anyhow::{Context, Result, bail};

use crate::http::validate_base_url;

use super::types::{ProwlarrCapsCategoryRaw, ProwlarrFieldRaw};

pub(super) fn field_i32(fields: &[ProwlarrFieldRaw], name: &str) -> Option<i32> {
    fields
        .iter()
        .find(|f| f.name.eq_ignore_ascii_case(name))
        .and_then(|f| f.value.as_ref())
        .and_then(|v| {
            v.as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i32>().ok()))
        })
}

pub(super) fn validate_http_url_no_creds(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.chars().any(char::is_control) {
        bail!("URL contains disallowed control characters");
    }
    let clean = validate_base_url(trimmed, trimmed)?;
    let parsed = url::Url::parse(&clean).context("Invalid URL")?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("URL must not contain embedded username or password credentials");
    }
    Ok(clean)
}

pub(super) fn flatten_caps_categories(
    cats: &[ProwlarrCapsCategoryRaw],
    depth: usize,
    out: &mut Vec<i32>,
) {
    if depth >= 8 {
        return;
    }
    for cat in cats {
        out.push(cat.id);
        if !cat.sub_categories.is_empty() {
            flatten_caps_categories(&cat.sub_categories, depth + 1, out);
        }
    }
}

/// Returns true if `indexer_url` matches Prowlarr's `{prowlarr_base}/{digits}/api` proxy form.
pub fn is_prowlarr_proxy_url(indexer_url: &str, prowlarr_base: &str) -> bool {
    let base = prowlarr_base.trim().trim_end_matches('/');
    if base.is_empty() {
        return false;
    }
    let url = indexer_url.trim().trim_end_matches('/');
    let Some(prefix_stripped) = url
        .get(..base.len())
        .filter(|head| head.eq_ignore_ascii_case(base))
        .map(|_| &url[base.len()..])
    else {
        return false;
    };
    let Some(rest) = prefix_stripped.strip_prefix('/') else {
        return false;
    };
    let Some((digits, tail)) = rest.split_once('/') else {
        return false;
    };
    !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && tail.eq_ignore_ascii_case("api")
}

/// Tag routing check that ignores the `"prowlarr"` provenance tag so all indexers stay usable unless
/// explicit media-routing tags were configured. Untagged media does NOT match tag-restricted indexers.
pub fn indexer_matches_tags(item_tags: &[i64], indexer_tags: &[(i64, &str)]) -> bool {
    let routing: Vec<i64> = indexer_tags
        .iter()
        .filter(|(_, label)| !label.trim().eq_ignore_ascii_case("prowlarr"))
        .map(|(id, _)| *id)
        .collect();
    if routing.is_empty() {
        return true;
    }
    routing.iter().any(|id| item_tags.contains(id))
}
