use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures::future::join_all;
use serde::{Deserialize, Serialize};

use crate::http::{
    HttpClientFactory, SMALL_MAX_RESPONSE_BYTES, deserialize_null_default, read_limited_text,
    redact_url_secrets, reject_cloud_metadata_url,
};
use crate::resilience::HttpResilience;

pub const TRASH_LQ_URL: &str =
    "https://raw.githubusercontent.com/TRaSH-Guides/Guides/master/docs/json/radarr/cf/lq.json";
pub const TRASH_BAD_DUAL_URL: &str =
    "https://raw.githubusercontent.com/TRaSH-Guides/Guides/master/docs/json/radarr/cf/bad-dual-groups.json";
pub const DICTIONARRY_BANNED_GROUPS_URL: &str =
    "https://raw.githubusercontent.com/Dictionarry-Hub/database/stable/custom_formats/Banned%20Groups.yml";

const BAD_GROUPS_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Debug, Clone, Default)]
pub struct BadGroupsFeedOverrides<'a> {
    pub trash_urls: Option<&'a [&'a str]>,
    pub dictionarry_url: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BadGroupsFetchResult {
    pub source: String,
    pub groups: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Deserialize)]
struct TrashBadGroupsFile {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    specifications: Vec<TrashBadGroupSpec>,
}

#[derive(Deserialize)]
struct TrashBadGroupSpec {
    #[serde(default)]
    name: String,
    #[serde(default)]
    implementation: String,
    #[serde(default)]
    negate: bool,
}

#[derive(Deserialize)]
struct DictionarryYamlFile {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    conditions: Vec<DictionarryCondition>,
}

#[derive(Deserialize)]
struct DictionarryCondition {
    #[serde(rename = "type", default)]
    cond_type: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    negate: bool,
}

fn is_valid_group_name(clean: &str) -> bool {
    !clean.is_empty()
        && clean.len() <= 40
        && !clean
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
}

fn insert_case_insensitive(map: &mut BTreeMap<String, String>, raw: &str) {
    let clean = raw.trim();
    if is_valid_group_name(clean) {
        map.entry(clean.to_ascii_lowercase())
            .or_insert_with(|| clean.to_string());
    }
}

fn parse_trash_json_with_warnings(body: &str) -> (Vec<String>, Option<String>) {
    let parsed = match serde_json::from_str::<TrashBadGroupsFile>(body) {
        Ok(v) => v,
        Err(err) => return (Vec::new(), Some(format!("Invalid TRaSH bad-groups JSON: {err}"))),
    };
    let mut out = BTreeMap::new();
    for spec in parsed.specifications {
        if spec.negate
            || !spec
                .implementation
                .eq_ignore_ascii_case("ReleaseGroupSpecification")
        {
            continue;
        }
        insert_case_insensitive(&mut out, &spec.name);
    }
    (out.into_values().collect(), None)
}

fn parse_dictionarry_yaml_with_warnings(body: &str) -> (Vec<String>, Option<String>) {
    let parsed = match serde_saphyr::from_str::<DictionarryYamlFile>(body) {
        Ok(v) => v,
        Err(err) => {
            return (
                Vec::new(),
                Some(format!("Invalid Dictionarry bad-groups YAML: {err}")),
            );
        }
    };
    let mut out = BTreeMap::new();
    for cond in parsed.conditions {
        if cond.negate || !cond.cond_type.eq_ignore_ascii_case("release_group") {
            continue;
        }
        insert_case_insensitive(&mut out, &cond.name);
    }
    (out.into_values().collect(), None)
}

/// Extract clean release group names from TRaSH Guides JSON (`specifications[].name`).
pub fn extract_groups_from_trash_json(body: &str) -> Vec<String> {
    parse_trash_json_with_warnings(body).0
}

/// Extract clean release group names from Dictionarry / Profilarr YAML via `serde-saphyr`.
pub fn extract_groups_from_dictionarry_yaml(body: &str) -> Vec<String> {
    parse_dictionarry_yaml_with_warnings(body).0
}

/// Parse custom URL body as either a JSON string array or newline/comma-separated plain text.
pub fn extract_groups_from_custom_body(body: &str) -> Vec<String> {
    if let Ok(arr) = serde_json::from_str::<Vec<String>>(body) {
        let mut out = BTreeMap::new();
        for item in arr {
            insert_case_insensitive(&mut out, &item);
        }
        return out.into_values().collect();
    }
    let mut out = BTreeMap::new();
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        for part in trimmed.split(',') {
            insert_case_insensitive(&mut out, part);
        }
    }
    out.into_values().collect()
}

async fn fetch_feed_text(
    http: &HttpClientFactory,
    resilience: &HttpResilience,
    raw_url: &str,
) -> Result<String> {
    let trimmed = raw_url.trim();
    reject_cloud_metadata_url(trimmed)?;
    let client = http.get_or_build_no_redirects(false, None).await?;
    let safe_url = redact_url_secrets(trimmed);
    let res = resilience
        .send_with_retry("bad_groups", || {
            client.get(trimmed).timeout(BAD_GROUPS_TIMEOUT)
        })
        .await
        .with_context(|| format!("Request failed for {safe_url}"))?;
    if !res.status().is_success() {
        bail!("Feed {safe_url} returned HTTP {}", res.status());
    }
    read_limited_text(res, SMALL_MAX_RESPONSE_BYTES)
        .await
        .with_context(|| format!("Failed reading feed body from {safe_url}"))
}

#[derive(Clone, Copy)]
enum FeedFormat {
    Trash,
    Dictionarry,
    Custom,
}

/// Fetch fresh community bad release groups from `"trash"`, `"dictionarry"`, `"both"`, or `"custom"`.
pub async fn fetch_bad_groups_feed(
    http: &HttpClientFactory,
    source: &str,
    custom_url: Option<&str>,
    overrides: BadGroupsFeedOverrides<'_>,
) -> Result<BadGroupsFetchResult> {
    let resilience = HttpResilience::new();
    fetch_bad_groups_feed_with_resilience(http, &resilience, source, custom_url, overrides).await
}

/// Fetch fresh community bad release groups using a caller-owned [`HttpResilience`] instance.
pub async fn fetch_bad_groups_feed_with_resilience(
    http: &HttpClientFactory,
    resilience: &HttpResilience,
    source: &str,
    custom_url: Option<&str>,
    overrides: BadGroupsFeedOverrides<'_>,
) -> Result<BadGroupsFetchResult> {
    let normalized = source.trim().to_ascii_lowercase();
    if !matches!(
        normalized.as_str(),
        "trash" | "dictionarry" | "both" | "custom"
    ) {
        bail!(
            "Unsupported bad-groups source '{source}'; expected 'trash', 'dictionarry', 'both', or 'custom'"
        );
    }

    let mut targets: Vec<(&str, FeedFormat)> = Vec::new();
    let default_trash = [TRASH_LQ_URL, TRASH_BAD_DUAL_URL];
    if normalized == "trash" || normalized == "both" {
        let urls = overrides.trash_urls.unwrap_or(&default_trash);
        for &url in urls {
            targets.push((url, FeedFormat::Trash));
        }
    }
    if normalized == "dictionarry" || normalized == "both" {
        let url = overrides
            .dictionarry_url
            .unwrap_or(DICTIONARRY_BANNED_GROUPS_URL);
        targets.push((url, FeedFormat::Dictionarry));
    }
    if normalized == "custom" {
        let url = custom_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .context("Custom bad-groups feed URL is required when source is 'custom'")?;
        reject_cloud_metadata_url(url)?;
        targets.push((url, FeedFormat::Custom));
    }

    let results = join_all(targets.into_iter().map(|(url, fmt)| async move {
        (fmt, fetch_feed_text(http, resilience, url).await)
    }))
    .await;

    let mut collected = BTreeMap::new();
    let mut warnings = Vec::new();
    let mut succeeded_parses = 0usize;

    for (fmt, res) in results {
        match res {
            Ok(text) => {
                let (groups, parse_warn) = match fmt {
                    FeedFormat::Trash => parse_trash_json_with_warnings(&text),
                    FeedFormat::Dictionarry => parse_dictionarry_yaml_with_warnings(&text),
                    FeedFormat::Custom => (extract_groups_from_custom_body(&text), None),
                };
                if let Some(w) = parse_warn {
                    warnings.push(w);
                } else {
                    succeeded_parses += 1;
                }
                for group in groups {
                    insert_case_insensitive(&mut collected, &group);
                }
            }
            Err(err) => warnings.push(err.to_string()),
        }
    }

    if succeeded_parses == 0 {
        bail!(
            "All bad-groups feed requests failed ({})",
            warnings.join("; ")
        );
    }

    Ok(BadGroupsFetchResult {
        source: normalized,
        groups: collected.into_values().collect(),
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::{DICTIONARRY_BANNED_GROUPS_URL, extract_groups_from_dictionarry_yaml};

    #[test]
    fn dictionarry_default_url_uses_stable_branch_and_parses_real_yaml_layout() {
        assert!(
            DICTIONARRY_BANNED_GROUPS_URL
                .ends_with("/Dictionarry-Hub/database/stable/custom_formats/Banned%20Groups.yml")
        );

        let yaml = r#"name: Banned Groups
description: Matches Release Groups that are Banned
tags:
- Banned
- Release Group
conditions:
- name: Release Group (Missing)
  negate: true
  pattern: Release Group (Missing)
  required: false
  type: release_group
- name: 4K4U
  negate: false
  pattern: 4K4U
  required: false
  type: release_group
- name: FGT
  negate: false
  pattern: FGT
  required: false
  type: release_group
"#;
        assert_eq!(
            extract_groups_from_dictionarry_yaml(yaml),
            vec!["4K4U", "FGT"]
        );
    }
}
