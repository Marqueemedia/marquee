//! Community bad release groups feed fetcher and parser (TRaSH Guides, Dictionarry/Profilarr, custom).
//!
//! Owns SSRF-safe HTTP fetching with optional `If-None-Match` (`304 Not Modified`) ETag support
//! and format-specific group extraction (JSON, YAML, plain-text). Does *not* own DB persistence.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures::future::join_all;
use reqwest::StatusCode;
use reqwest::header::{ETAG, IF_NONE_MATCH};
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
    pub if_none_match: Option<&'a str>,
    pub url_etags: Option<&'a BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BadGroupsFetchResult {
    pub source: String,
    pub groups: Vec<String>,
    pub warnings: Vec<String>,
    #[serde(default)]
    pub etag: Option<String>,
    #[serde(default)]
    pub not_modified: bool,
    /// `true` when at least one source URL failed to fetch/parse (callers must NOT wipe existing groups).
    #[serde(default)]
    pub partial: bool,
    /// Per-URL ETag map captured across multi-URL feeds (`"trash"`, `"both"`).
    #[serde(default)]
    pub url_etags: BTreeMap<String, String>,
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
    #[serde(default)]
    fields: serde_json::Value,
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
        && !clean.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '<' | '>' | '{' | '}' | '"' | '=' | '/' | ';' | ':')
        })
}

fn insert_case_insensitive(map: &mut BTreeMap<String, String>, raw: &str) {
    let clean = raw.trim();
    if is_valid_group_name(clean) {
        map.entry(clean.to_ascii_lowercase())
            .or_insert_with(|| clean.to_string());
    }
}

/// Extract literal group names from simple TRaSH regexes like `^(A|B|C)$` or `(?i)\b(FOO|BAR)\b`.
fn extract_literal_groups_from_regex(pattern: &str) -> Vec<String> {
    let mut s = pattern.trim();
    for prefix in ["(?i)", "^"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest;
        }
    }
    if let Some(rest) = s.strip_suffix('$') {
        s = rest;
    }
    if let Some(inner) = s
        .strip_prefix("(?:")
        .and_then(|r| r.strip_suffix(')'))
        .or_else(|| s.strip_prefix('(').and_then(|r| r.strip_suffix(')')))
    {
        s = inner;
    }
    let mut out = Vec::new();
    for part in s.split('|') {
        let cleaned = part.trim().replace(r"\.", ".").replace(r"\-", "-");
        if is_valid_group_name(&cleaned)
            && !cleaned
                .chars()
                .any(|c| matches!(c, '\\' | '[' | ']' | '(' | ')' | '?' | '*' | '+' | '^' | '$'))
        {
            out.push(cleaned);
        }
    }
    out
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
        let before = out.len();
        if let Some(val) = spec.fields.get("value").and_then(serde_json::Value::as_str) {
            for grp in extract_literal_groups_from_regex(val) {
                insert_case_insensitive(&mut out, &grp);
            }
        }
        if out.len() == before {
            insert_case_insensitive(&mut out, &spec.name);
        }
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

fn parse_custom_body_with_warnings(body: &str) -> (Vec<String>, Option<String>) {
    let trimmed = body.trim();
    let lower_head = trimmed.chars().take(64).collect::<String>().to_ascii_lowercase();
    if lower_head.starts_with("<!doctype") || lower_head.starts_with("<html") {
        return (
            Vec::new(),
            Some("Custom bad-groups feed returned HTML instead of a group list".to_string()),
        );
    }
    if trimmed.starts_with('{') {
        return (
            Vec::new(),
            Some("Custom bad-groups feed returned a JSON object instead of a string array".to_string()),
        );
    }
    (extract_groups_from_custom_body(body), None)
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

enum FeedFetchOutcome {
    NotModified,
    Updated { text: String, etag: Option<String> },
}

async fn fetch_feed_text(
    http: &HttpClientFactory,
    resilience: &HttpResilience,
    raw_url: &str,
    if_none_match: Option<&str>,
) -> Result<FeedFetchOutcome> {
    let trimmed = raw_url.trim();
    reject_cloud_metadata_url(trimmed)?;
    let client = http.get_or_build_no_redirects(false, None).await?;
    let safe_url = redact_url_secrets(trimmed);
    let etag_req = if_none_match
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let res = resilience
        .send_with_retry("bad_groups", || {
            let mut req = client.get(trimmed).timeout(BAD_GROUPS_TIMEOUT);
            if let Some(ref tag) = etag_req {
                req = req.header(IF_NONE_MATCH, tag);
            }
            req
        })
        .await
        .with_context(|| format!("Request failed for {safe_url}"))?;
    if res.status() == StatusCode::NOT_MODIFIED {
        return Ok(FeedFetchOutcome::NotModified);
    }
    if !res.status().is_success() {
        bail!("Feed {safe_url} returned HTTP {}", res.status());
    }
    let etag = res
        .headers()
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let text = read_limited_text(res, SMALL_MAX_RESPONSE_BYTES)
        .await
        .with_context(|| format!("Failed reading feed body from {safe_url}"))?;
    Ok(FeedFetchOutcome::Updated { text, etag })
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

    let total_targets = targets.len();
    let single_target = total_targets == 1;
    let saved_etags = overrides.url_etags;
    let fallback_single_etag = if single_target {
        overrides.if_none_match
    } else {
        None
    };

    let results = join_all(targets.into_iter().map(|(url, fmt)| {
        let req_etag = saved_etags
            .and_then(|m| m.get(url).map(String::as_str))
            .or(fallback_single_etag);
        async move {
            (
                url.to_string(),
                fmt,
                fetch_feed_text(http, resilience, url, req_etag).await,
            )
        }
    }))
    .await;

    let mut collected = BTreeMap::new();
    let mut warnings = Vec::new();
    let mut new_url_etags: BTreeMap<String, String> = BTreeMap::new();
    let mut succeeded_parses = 0usize;
    let mut not_modified_count = 0usize;
    let mut captured_etag: Option<String> = None;

    for (url, fmt, res) in results {
        match res {
            Ok(FeedFetchOutcome::NotModified) => {
                not_modified_count += 1;
                if let Some(prev) = saved_etags
                    .and_then(|m| m.get(&url))
                    .cloned()
                    .or_else(|| fallback_single_etag.map(str::to_string))
                {
                    new_url_etags.insert(url, prev);
                }
            }
            Ok(FeedFetchOutcome::Updated { text, etag }) => {
                if single_target {
                    captured_etag = etag.clone();
                }
                if let Some(tag) = etag {
                    new_url_etags.insert(url.clone(), tag);
                }
                let (groups, parse_warn) = match fmt {
                    FeedFormat::Trash => parse_trash_json_with_warnings(&text),
                    FeedFormat::Dictionarry => parse_dictionarry_yaml_with_warnings(&text),
                    FeedFormat::Custom => parse_custom_body_with_warnings(&text),
                };
                if let Some(w) = parse_warn {
                    warnings.push(w);
                    new_url_etags.remove(&url);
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

    if total_targets > 0 && not_modified_count == total_targets {
        return Ok(BadGroupsFetchResult {
            source: normalized,
            groups: Vec::new(),
            warnings,
            etag: fallback_single_etag.map(str::to_string),
            not_modified: true,
            partial: false,
            url_etags: new_url_etags,
        });
    }

    if succeeded_parses == 0 && not_modified_count == 0 {
        bail!(
            "All bad-groups feed requests failed ({})",
            warnings.join("; ")
        );
    }

    // Mark `partial = true` whenever any target failed to fetch/parse OR only a subset updated
    // (mixed 304 + 200), so callers never wipe previously cached groups from unchanged/failed URLs.
    let partial = (succeeded_parses + not_modified_count) < total_targets || not_modified_count > 0;

    Ok(BadGroupsFetchResult {
        source: normalized,
        groups: collected.into_values().collect(),
        warnings,
        etag: captured_etag,
        not_modified: false,
        partial,
        url_etags: new_url_etags,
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

    #[tokio::test]
    async fn custom_feed_honors_if_none_match_304_not_modified() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/bad-groups.txt"))
            .and(header("If-None-Match", "\"bg-v1\""))
            .respond_with(ResponseTemplate::new(304))
            .mount(&srv)
            .await;

        let url = format!("{}/bad-groups.txt", srv.uri());
        let res = super::fetch_bad_groups_feed(
            &crate::http::HttpClientFactory::new_default(),
            "custom",
            Some(&url),
            super::BadGroupsFeedOverrides {
                if_none_match: Some("\"bg-v1\""),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(res.not_modified);
        assert!(res.groups.is_empty());
        assert_eq!(res.etag.as_deref(), Some("\"bg-v1\""));
    }
}
