//! Hardened TRaSH Guides (JSON) and Profilarr/Dictionarry (YAML) quality sync client.
//!
//! Owns `QualitySyncClient`, `list_catalog_profiles`, `fetch_sync_bundle`, `parse_raw_payload`,
//! and public re-exports. Does *not* own DTOs (`sync::dto`), GitHub/manifest HTTP transport
//! (`sync::fetch`), or pure format/profile converters (`sync::mapper`).
//! Invariants: completely decoupled from DB persistence; blocks HTTP redirects, enforces
//! SSRF/same-origin confinement, and scopes GitHub bearer tokens strictly to HTTPS GitHub hosts.

mod dto;
mod fetch;
mod mapper;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use anyhow::{Result, bail};
use futures::stream::StreamExt;
use secrecy::{ExposeSecret, SecretString};

use crate::http::{HttpClientFactory, redact_url_secrets};
use crate::resilience::HttpResilience;

pub use self::dto::{
    CatalogKind, CatalogProfileEntry, ParsedRawPayload, QualitySyncResult, SyncedCustomFormat,
    SyncedQualityProfile,
};
pub use self::mapper::{map_arr_numeric_field, map_trash_implementation, slug_from_url, slugify};

use self::dto::{
    ProfilarrCustomFormat, ProfilarrQualityProfile, SourceListing, TrashCustomFormat,
    TrashQualityProfile,
};
use self::mapper::{
    convert_profilarr_cf, convert_profilarr_profile, convert_trash_cf, convert_trash_profile,
    is_sonarr_media_type, url_filename_stem,
};

const SYNC_TIMEOUT: Duration = Duration::from_secs(15);
const FETCH_CONCURRENCY: usize = 8;
const MAX_CUSTOM_FORMAT_URLS: usize = 500;
const MAX_PROFILE_URLS: usize = 200;
const MAX_QUALITY_NESTING_DEPTH: usize = 16;

/// Hardened TRaSH Guides (JSON) & Profilarr/Dictionarry (YAML via `serde-saphyr`) sync client.
/// Completely decoupled from DB persistence, redirect-safe, and token-scoped to HTTPS GitHub hosts only.
#[derive(Clone)]
pub struct QualitySyncClient {
    http: HttpClientFactory,
    resilience: HttpResilience,
    github_token: Option<SecretString>,
}

impl std::fmt::Debug for QualitySyncClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QualitySyncClient")
            .field("has_github_token", &self.github_token.is_some())
            .finish()
    }
}

impl QualitySyncClient {
    pub fn new(http: HttpClientFactory) -> Self {
        Self {
            http,
            resilience: HttpResilience::new(),
            github_token: None,
        }
    }

    pub fn with_resilience(mut self, resilience: HttpResilience) -> Self {
        self.resilience = resilience;
        self
    }

    pub fn with_github_token(mut self, token: Option<SecretString>) -> Self {
        self.github_token = token.filter(|t| !t.expose_secret().trim().is_empty());
        self
    }

    /// Lists available quality profiles in a remote TRaSH or Profilarr repository.
    pub async fn list_catalog_profiles(
        &self,
        kind: &str,
        repo_url: &str,
        branch: &str,
        media_type: &str,
    ) -> Result<Vec<CatalogProfileEntry>> {
        let catalog_kind = CatalogKind::parse(kind)?;
        let (profiles_dir, extensions): (String, &[&str]) = match catalog_kind {
            CatalogKind::Profilarr => ("profiles".to_string(), &[".yml", ".yaml"]),
            CatalogKind::Trash => {
                let section = if is_sonarr_media_type(media_type) {
                    "sonarr"
                } else {
                    "radarr"
                };
                (
                    format!("docs/json/{section}/quality-profiles"),
                    &[".json"],
                )
            }
        };

        let SourceListing::Files {
            mut profile_urls, ..
        } = self
            .resolve_source_files(repo_url, branch, None, &profiles_dir, extensions, None)
            .await?
        else {
            return Ok(Vec::new());
        };
        profile_urls.truncate(MAX_PROFILE_URLS);

        let mut entries = Vec::with_capacity(profile_urls.len());
        for url in profile_urls {
            let decoded = url_filename_stem(&url);
            let display_name = decoded
                .replace(['-', '_'], " ")
                .split_whitespace()
                .map(|w| {
                    let mut chars = w.chars();
                    match chars.next() {
                        Some(c) => format!("{}{}", c.to_ascii_uppercase(), chars.as_str()),
                        None => String::new(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            let slug = slugify(&decoded);
            entries.push(CatalogProfileEntry {
                name: display_name,
                slug,
                download_url: url,
                kind: catalog_kind.as_str().to_string(),
                media_type: media_type.to_string(),
            });
        }
        entries.sort_by_key(|a| a.name.to_ascii_lowercase());
        Ok(entries)
    }

    /// Fetches and converts a full or profile-filtered TRaSH/Profilarr bundle with ETag support.
    /// Clears `etag` in the result whenever any individual file fetch fails so partial runs retry cleanly.
    pub async fn fetch_sync_bundle(
        &self,
        kind: &str,
        repo_url: &str,
        branch: &str,
        media_type: &str,
        selected_profile_urls: &[String],
        if_none_match: Option<&str>,
    ) -> Result<QualitySyncResult> {
        let catalog_kind = CatalogKind::parse(kind)?;
        let is_sonarr = is_sonarr_media_type(media_type);
        let (cf_dir, profiles_dir, extensions): (String, String, &[&str]) = match catalog_kind {
            CatalogKind::Profilarr => (
                "custom_formats".to_string(),
                "profiles".to_string(),
                &[".yml", ".yaml"],
            ),
            CatalogKind::Trash => {
                let section = if is_sonarr { "sonarr" } else { "radarr" };
                (
                    format!("docs/json/{section}/cf"),
                    format!("docs/json/{section}/quality-profiles"),
                    &[".json"],
                )
            }
        };

        let listing = self
            .resolve_source_files(
                repo_url,
                branch,
                Some(&cf_dir),
                &profiles_dir,
                extensions,
                if_none_match,
            )
            .await?;

        let SourceListing::Files {
            allow_github_auth,
            mut etag,
            mut cf_urls,
            profile_urls,
            regex_pattern_urls,
            mut warnings,
        } = listing
        else {
            return Ok(QualitySyncResult {
                kind: catalog_kind.as_str().to_string(),
                skipped_not_modified: true,
                etag: if_none_match.map(str::to_string),
                custom_formats: Vec::new(),
                profiles: Vec::new(),
                warnings: Vec::new(),
            });
        };

        let selected_exact: BTreeSet<&str> = selected_profile_urls
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        let selected_slugs: BTreeSet<String> = selected_exact
            .iter()
            .map(|s| slugify(s))
            .filter(|s| !s.is_empty())
            .collect();
        let mut target_profile_urls: Vec<String> = if selected_exact.is_empty() {
            profile_urls
        } else {
            profile_urls
                .into_iter()
                .filter(|u| {
                    selected_exact.contains(u.as_str())
                        || selected_slugs.contains(&slug_from_url(u, ""))
                })
                .collect()
        };

        if cf_urls.len() > MAX_CUSTOM_FORMAT_URLS {
            warnings.push(format!(
                "Truncated custom formats list from {} to {MAX_CUSTOM_FORMAT_URLS}",
                cf_urls.len()
            ));
            cf_urls.truncate(MAX_CUSTOM_FORMAT_URLS);
        }
        if target_profile_urls.len() > MAX_PROFILE_URLS {
            warnings.push(format!(
                "Truncated profiles list from {} to {MAX_PROFILE_URLS}",
                target_profile_urls.len()
            ));
            target_profile_urls.truncate(MAX_PROFILE_URLS);
        }

        // When explicit profiles were requested and 0 matched, warn and clear ETag so future
        // syncs don't short-circuit with `304 Not Modified` silently.
        if !selected_exact.is_empty() && target_profile_urls.is_empty() {
            warnings.push(
                "No remote profiles matched the selected profile URLs or slugs".to_string(),
            );
            return Ok(QualitySyncResult {
                kind: catalog_kind.as_str().to_string(),
                skipped_not_modified: false,
                etag: None,
                custom_formats: Vec::new(),
                profiles: Vec::new(),
                warnings,
            });
        }

        let mut total_attempted = 0usize;
        let mut fetch_failures = 0usize;
        let mut cf_fetch_failures = 0usize;

        total_attempted += target_profile_urls.len();
        let (custom_formats, profiles) = match catalog_kind {
            CatalogKind::Profilarr => {
                // Fetch shared `regex_patterns/*.yml` library when present so CF conditions referencing
                // pattern names resolve to real regexes instead of matching display names literally.
                let mut regex_patterns = std::collections::HashMap::new();
                if !regex_pattern_urls.is_empty() && (selected_exact.is_empty() || !target_profile_urls.is_empty()) {
                    let mut rp_stream = self.fetch_stream(regex_pattern_urls, allow_github_auth);
                    while let Some((url, res)) = rp_stream.next().await {
                        let safe_url = redact_url_secrets(&url);
                        match res {
                            Err(err) => {
                                cf_fetch_failures += 1;
                                warnings.push(format!(
                                    "Failed fetching Profilarr regex pattern {safe_url}: {err}"
                                ));
                            }
                            Ok(txt) => {
                                if let Ok(pat) = serde_saphyr::from_str::<dto::ProfilarrRegexPattern>(&txt)
                                    && !pat.name.trim().is_empty()
                                    && !pat.pattern.trim().is_empty()
                                {
                                    regex_patterns.insert(
                                        pat.name.trim().to_ascii_lowercase(),
                                        pat.pattern,
                                    );
                                }
                            }
                        }
                    }
                }

                let mut parsed_profiles = Vec::new();
                let mut needed_cf_names = BTreeSet::new();
                let mut prof_stream = self.fetch_stream(target_profile_urls, allow_github_auth);
                while let Some((url, res)) = prof_stream.next().await {
                    let safe_url = redact_url_secrets(&url);
                    match res {
                        Err(err) => {
                            fetch_failures += 1;
                            warnings.push(format!(
                                "Failed fetching Profilarr profile {safe_url}: {err}"
                            ));
                        }
                        Ok(txt) => {
                            match serde_saphyr::from_str::<ProfilarrQualityProfile>(&txt) {
                                Ok(prof) => {
                                    for cf in prof.effective_custom_formats(is_sonarr) {
                                        needed_cf_names.insert(cf.name.to_ascii_lowercase());
                                    }
                                    parsed_profiles.push((url, prof));
                                }
                                Err(err) => warnings.push(format!(
                                    "Skipped invalid Profilarr profile {safe_url}: {err}"
                                )),
                            }
                            drop(txt);
                        }
                    }
                }

                let mut custom_formats = Vec::new();
                let mut name_to_ext_id = BTreeMap::new();
                if selected_exact.is_empty() || !parsed_profiles.is_empty() {
                    total_attempted += cf_urls.len();
                    let mut cf_stream = self.fetch_stream(cf_urls, allow_github_auth);
                    while let Some((url, res)) = cf_stream.next().await {
                        let safe_url = redact_url_secrets(&url);
                        match res {
                            Err(err) => {
                                fetch_failures += 1;
                                cf_fetch_failures += 1;
                                warnings
                                    .push(format!("Failed fetching Profilarr CF {safe_url}: {err}"));
                            }
                            Ok(txt) => {
                                match serde_saphyr::from_str::<ProfilarrCustomFormat>(&txt) {
                                    Ok(cf) => {
                                        let lower = cf.name.to_ascii_lowercase();
                                        if selected_exact.is_empty()
                                            || needed_cf_names.contains(&lower)
                                        {
                                            let slug = slug_from_url(&url, &cf.name);
                                            let external_id = format!("profilarr:{slug}");
                                            match convert_profilarr_cf(&cf, &external_id, &regex_patterns) {
                                                Ok(converted) => {
                                                    name_to_ext_id.insert(lower, external_id);
                                                    custom_formats.push(converted);
                                                }
                                                Err(reason) => warnings.push(reason),
                                            }
                                        }
                                    }
                                    Err(err) => warnings.push(format!(
                                        "Skipped invalid Profilarr CF {safe_url}: {err}"
                                    )),
                                }
                                drop(txt);
                            }
                        }
                    }
                }

                // Refuse to emit incomplete profiles when CF/regex-pattern fetches failed so
                // `apply_sync_bundle` never wipes existing `-10000` blockers on transient errors.
                let profiles = if cf_fetch_failures > 0 && !parsed_profiles.is_empty() {
                    warnings.push(
                        "Skipped updating profiles because one or more custom formats or regex patterns failed to fetch"
                            .to_string(),
                    );
                    Vec::new()
                } else {
                    parsed_profiles
                        .into_iter()
                        .map(|(url, prof)| {
                            let slug = slug_from_url(&url, &prof.name);
                            let external_id = format!("profilarr:{slug}");
                            convert_profilarr_profile(
                                &prof,
                                media_type,
                                is_sonarr,
                                &external_id,
                                Some(slug),
                                &name_to_ext_id,
                            )
                        })
                        .collect()
                };

                (custom_formats, profiles)
            }
            CatalogKind::Trash => {
                let mut parsed_profiles = Vec::new();
                let mut needed_trash_ids = BTreeSet::new();
                let mut needed_cf_names = BTreeSet::new();
                let mut prof_stream = self.fetch_stream(target_profile_urls, allow_github_auth);
                while let Some((url, res)) = prof_stream.next().await {
                    let safe_url = redact_url_secrets(&url);
                    match res {
                        Err(err) => {
                            fetch_failures += 1;
                            warnings
                                .push(format!("Failed fetching TRaSH profile {safe_url}: {err}"));
                        }
                        Ok(txt) => {
                            match serde_json::from_str::<TrashQualityProfile>(&txt) {
                                Ok(prof) => {
                                    for (cf_name, tid) in &prof.format_items {
                                        needed_trash_ids.insert(tid.clone());
                                        needed_cf_names.insert(cf_name.to_ascii_lowercase());
                                    }
                                    for cf_name in prof.format_scores.keys() {
                                        needed_cf_names.insert(cf_name.to_ascii_lowercase());
                                    }
                                    parsed_profiles.push((url, prof));
                                }
                                Err(err) => warnings.push(format!(
                                    "Skipped invalid TRaSH profile {safe_url}: {err}"
                                )),
                            }
                            drop(txt);
                        }
                    }
                }

                let mut custom_formats = Vec::new();
                let mut trash_id_to_ext_id = BTreeMap::new();
                let mut name_to_ext_id = BTreeMap::new();
                let mut cf_trash_scores: BTreeMap<String, BTreeMap<String, i32>> = BTreeMap::new();

                if selected_exact.is_empty() || !parsed_profiles.is_empty() {
                    total_attempted += cf_urls.len();
                    let mut cf_stream = self.fetch_stream(cf_urls, allow_github_auth);
                    while let Some((url, res)) = cf_stream.next().await {
                        let safe_url = redact_url_secrets(&url);
                        match res {
                            Err(err) => {
                                fetch_failures += 1;
                                cf_fetch_failures += 1;
                                warnings
                                    .push(format!("Failed fetching TRaSH CF {safe_url}: {err}"));
                            }
                            Ok(txt) => {
                                match serde_json::from_str::<TrashCustomFormat>(&txt) {
                                    Ok(cf) => {
                                        let lower = cf.name.to_ascii_lowercase();
                                        if selected_exact.is_empty()
                                            || needed_trash_ids.contains(&cf.trash_id)
                                            || needed_cf_names.contains(&lower)
                                        {
                                            match convert_trash_cf(&cf, is_sonarr) {
                                                Ok(converted) => {
                                                    if !cf.trash_scores.is_empty() {
                                                        cf_trash_scores.insert(
                                                            converted.external_id.clone(),
                                                            cf.trash_scores,
                                                        );
                                                    }
                                                    trash_id_to_ext_id.insert(
                                                        cf.trash_id.clone(),
                                                        converted.external_id.clone(),
                                                    );
                                                    name_to_ext_id
                                                        .insert(lower, converted.external_id.clone());
                                                    custom_formats.push(converted);
                                                }
                                                Err(reason) => warnings.push(reason),
                                            }
                                        }
                                    }
                                    Err(err) => warnings.push(format!(
                                        "Skipped invalid TRaSH CF {safe_url}: {err}"
                                    )),
                                }
                                drop(txt);
                            }
                        }
                    }
                }

                let profiles = if cf_fetch_failures > 0 && !parsed_profiles.is_empty() {
                    warnings.push(
                        "Skipped updating profiles because one or more TRaSH custom formats failed to fetch"
                            .to_string(),
                    );
                    Vec::new()
                } else {
                    parsed_profiles
                        .into_iter()
                        .map(|(url, prof)| {
                            let slug = slug_from_url(&url, &prof.name);
                            convert_trash_profile(
                                &prof,
                                media_type,
                                Some(slug),
                                &trash_id_to_ext_id,
                                &name_to_ext_id,
                                &cf_trash_scores,
                            )
                        })
                        .collect()
                };

                (custom_formats, profiles)
            }
        };

        if total_attempted > 0 && fetch_failures == total_attempted {
            bail!(
                "All {} quality sync file requests failed ({})",
                total_attempted,
                warnings.join("; ")
            );
        }
        if fetch_failures > 0 {
            etag = None;
        }

        Ok(QualitySyncResult {
            kind: catalog_kind.as_str().to_string(),
            skipped_not_modified: false,
            etag,
            custom_formats,
            profiles,
            warnings,
        })
    }

    /// Parse a pasted Profilarr YAML or TRaSH JSON payload purely without database access.
    pub fn parse_raw_payload(
        kind: &str,
        media_type: &str,
        payload: &str,
    ) -> Result<ParsedRawPayload> {
        let is_sonarr = is_sonarr_media_type(media_type);
        match CatalogKind::parse(kind)? {
            CatalogKind::Profilarr => {
                if let Ok(cf) = serde_saphyr::from_str::<ProfilarrCustomFormat>(payload)
                    && !cf.conditions.is_empty()
                {
                    let slug = slugify(&cf.name);
                    let ext_id = format!("profilarr:{slug}");
                    let converted = convert_profilarr_cf(&cf, &ext_id, &std::collections::HashMap::new())
                        .map_err(anyhow::Error::msg)?;
                    return Ok(ParsedRawPayload::CustomFormat(converted));
                }
                if let Ok(prof) = serde_saphyr::from_str::<ProfilarrQualityProfile>(payload)
                    && (!prof.qualities.is_empty()
                        || prof.cutoff_quality.is_some()
                        || !prof.effective_custom_formats(is_sonarr).is_empty())
                {
                    let slug = slugify(&prof.name);
                    let ext_id = format!("profilarr:{slug}");
                    return Ok(ParsedRawPayload::QualityProfile(convert_profilarr_profile(
                        &prof,
                        media_type,
                        is_sonarr,
                        &ext_id,
                        Some(slug),
                        &BTreeMap::new(),
                    )));
                }
                bail!(
                    "Could not parse payload as a Profilarr Custom Format or Quality Profile YAML"
                );
            }
            CatalogKind::Trash => {
                if let Ok(cf) = serde_json::from_str::<TrashCustomFormat>(payload)
                    && !cf.specifications.is_empty()
                {
                    let converted = convert_trash_cf(&cf, is_sonarr).map_err(anyhow::Error::msg)?;
                    return Ok(ParsedRawPayload::CustomFormat(converted));
                }
                if let Ok(prof) = serde_json::from_str::<TrashQualityProfile>(payload)
                    && (!prof.items.is_empty()
                        || prof.cutoff.is_some()
                        || !prof.format_items.is_empty()
                        || !prof.format_scores.is_empty())
                {
                    let slug = slugify(&prof.name);
                    return Ok(ParsedRawPayload::QualityProfile(convert_trash_profile(
                        &prof,
                        media_type,
                        (!slug.is_empty()).then_some(slug),
                        &BTreeMap::new(),
                        &BTreeMap::new(),
                        &BTreeMap::new(),
                    )));
                }
                bail!(
                    "Could not parse payload as a TRaSH Guides Custom Format or Quality Profile JSON"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fetch::{is_github_host, is_safe_manifest_segment};
    use super::*;

    #[test]
    fn github_host_rejects_embedded_credentials_and_http() {
        assert!(is_github_host("https://api.github.com/repos/a/b"));
        assert!(is_github_host(
            "https://raw.githubusercontent.com/a/b/main/x.json"
        ));
        assert!(!is_github_host("http://api.github.com/repos/a/b"));
        assert!(!is_github_host(
            "https://user:pass@api.github.com/repos/a/b"
        ));
        assert!(!is_github_host("https://evil.example.com/repos/a/b"));
    }

    #[test]
    fn manifest_segment_rejects_traversal_and_control_chars() {
        assert!(is_safe_manifest_segment("profile-1.yml"));
        assert!(!is_safe_manifest_segment(".."));
        assert!(!is_safe_manifest_segment("%2e%2e"));
        assert!(!is_safe_manifest_segment("bad\nfile.yml"));
        assert!(!is_safe_manifest_segment("bad%0afile.yml"));
    }

    #[test]
    fn trash_language_except_language_emits_language_except_and_maps_radarr_sonarr_tables() {
        let not_english_json = r#"{
            "trash_id": "lang-not-en",
            "name": "Language: Not English",
            "trash_scores": { "default": -10000 },
            "specifications": [
                {
                    "name": "Not English Language",
                    "implementation": "LanguageSpecification",
                    "negate": false,
                    "required": true,
                    "fields": { "value": 1, "exceptLanguage": true }
                },
                {
                    "name": "Double Negated",
                    "implementation": "LanguageSpecification",
                    "negate": true,
                    "required": false,
                    "fields": { "value": 2, "exceptLanguage": true }
                }
            ]
        }"#;
        let ParsedRawPayload::CustomFormat(cf) =
            QualitySyncClient::parse_raw_payload("trash", "movie", not_english_json).unwrap()
        else {
            panic!("expected CustomFormat");
        };
        assert_eq!(cf.conditions[0].condition_type, "language_except");
        assert_eq!(cf.conditions[0].pattern, "English");
        assert!(
            !cf.conditions[0].negate,
            "exceptLanguage=true with negate=false must emit language_except without flipping negate"
        );
        assert_eq!(cf.conditions[1].condition_type, "language_except");
        assert!(
            cf.conditions[1].negate,
            "exceptLanguage=true with negate=true must preserve negate=true"
        );
        assert_eq!(cf.trash_scores.get("default"), Some(&-10000));

        // Radarr vs Sonarr numeric language mapping table
        assert_eq!(
            map_arr_numeric_field(
                "LanguageSpecification",
                &serde_json::Number::from(13),
                false
            ),
            Some("Vietnamese".to_string())
        );
        assert_eq!(
            map_arr_numeric_field(
                "LanguageSpecification",
                &serde_json::Number::from(20),
                false
            ),
            Some("Greek".to_string())
        );
        assert_eq!(
            map_arr_numeric_field(
                "LanguageSpecification",
                &serde_json::Number::from(27),
                false
            ),
            Some("Romanian".to_string())
        );
        assert_eq!(
            map_arr_numeric_field(
                "LanguageSpecification",
                &serde_json::Number::from(27),
                true
            ),
            Some("Hindi".to_string())
        );
        assert_eq!(
            map_arr_numeric_field(
                "LanguageSpecification",
                &serde_json::Number::from(35),
                true
            ),
            Some("Romanian".to_string())
        );
        assert_eq!(
            map_arr_numeric_field(
                "LanguageSpecification",
                &serde_json::Number::from(44),
                false
            ),
            Some("Indonesian".to_string())
        );
    }

    #[test]
    fn real_dictionarry_profilarr_yaml_cf_and_profile_parse_faithfully() {
        let cf_yaml = r#"
name: 2160p Remux Freeleech
description: Real Dictionarry-Hub typed conditions fixture
include_when_renaming: false
conditions:
  - name: 2160p
    type: resolution
    resolution: 2160p
    negate: false
    required: true
  - name: BluRay
    type: source
    source: bluray
    negate: false
    required: true
  - name: Remux
    type: quality_modifier
    quality_modifier: remux
    negate: false
    required: true
  - name: Not French
    type: language
    language: French
    exceptLanguage: true
    negate: false
    required: true
  - name: Freeleech
    type: indexer_flag
    flag: G_Freeleech
    negate: false
    required: false
  - name: Size Bounds
    type: size
    min: 20
    max: 120
    negate: false
    required: false
"#;
        let ParsedRawPayload::CustomFormat(cf) =
            QualitySyncClient::parse_raw_payload("profilarr", "movie", cf_yaml).unwrap()
        else {
            panic!("expected CustomFormat");
        };
        assert_eq!(cf.conditions.len(), 6);
        assert_eq!(cf.conditions[0].condition_type, "resolution");
        assert_eq!(cf.conditions[0].pattern, "2160p");
        assert_eq!(cf.conditions[1].condition_type, "source");
        assert_eq!(cf.conditions[1].pattern, "BluRay");
        assert_eq!(cf.conditions[2].condition_type, "quality_modifier");
        assert_eq!(cf.conditions[2].pattern, "REMUX");
        assert_eq!(cf.conditions[3].condition_type, "language_except");
        assert_eq!(cf.conditions[3].pattern, "French");
        assert!(!cf.conditions[3].negate);
        assert_eq!(cf.conditions[4].condition_type, "indexer_flag");
        assert_eq!(cf.conditions[4].pattern, "G_Freeleech");
        assert_eq!(cf.conditions[5].condition_type, "size");
        assert_eq!(cf.conditions[5].pattern, "20..120");

        let prof_yaml = r#"
name: 1080p Balanced
upgrades_allowed: true
min_custom_format_score: -500
upgrade_until_score: 2500
min_score_increment: 10
upgrade_until:
  id: 7
  name: Bluray-1080p
qualities:
  - id: 7
    name: Bluray-1080p
    allowed: true
  - id: -1
    name: WEB 1080p
    allowed: true
    qualities:
      - id: 3
        name: WEBDL-1080p
      - id: 12
        name: WEBRip-1080p
custom_formats:
  - name: Shared HDR
    score: 500
custom_formats_radarr:
  - name: IMAX Enhanced
    score: 800
custom_formats_sonarr:
  - name: Season Pack
    score: 600
"#;
        let ParsedRawPayload::QualityProfile(movie_prof) =
            QualitySyncClient::parse_raw_payload("profilarr", "movie", prof_yaml).unwrap()
        else {
            panic!("expected QualityProfile");
        };
        assert!(movie_prof.upgrade_allowed);
        assert_eq!(movie_prof.cutoff_quality, "Bluray-1080p");
        assert_eq!(movie_prof.min_format_score, -500);
        assert_eq!(movie_prof.cutoff_format_score, 2500);
        assert_eq!(movie_prof.min_upgrade_increment, 10);
        assert_eq!(
            movie_prof.format_scores.get("profilarr:shared-hdr"),
            Some(&500)
        );
        assert_eq!(
            movie_prof.format_scores.get("profilarr:imax-enhanced"),
            Some(&800)
        );
        assert!(
            !movie_prof
                .format_scores
                .contains_key("profilarr:season-pack")
        );

        let ParsedRawPayload::QualityProfile(tv_prof) =
            QualitySyncClient::parse_raw_payload("profilarr", "series", prof_yaml).unwrap()
        else {
            panic!("expected QualityProfile");
        };
        assert_eq!(
            tv_prof.format_scores.get("profilarr:season-pack"),
            Some(&600)
        );
        assert!(
            !tv_prof
                .format_scores
                .contains_key("profilarr:imax-enhanced")
        );
    }

    #[test]
    fn mapper_merge_tier_entry_repositions_promoted_alias_tiers() {
        use std::collections::BTreeMap;
        use super::mapper::merge_tier_entry;

        let mut order = Vec::new();
        let mut map = BTreeMap::new();
        // Disallowed BR-DISK alias maps to Bluray-1080p first.
        merge_tier_entry(&mut order, &mut map, "Bluray-1080p".to_string(), false, None, None, None);
        // Remux-1080p is allowed at higher priority.
        merge_tier_entry(&mut order, &mut map, "Remux-1080p".to_string(), true, None, None, None);
        // Allowed Bluray-1080p appears after Remux-1080p and must be repositioned behind it.
        merge_tier_entry(&mut order, &mut map, "Bluray-1080p".to_string(), true, Some(10.0), Some(80.0), None);
        assert_eq!(order, vec!["Remux-1080p", "Bluray-1080p"]);
        assert!(map["Bluray-1080p"].allowed);
        assert_eq!(map["Bluray-1080p"].min_mb_per_min, Some(10.0));
    }

    #[test]
    fn slugify_hashes_non_ascii_names_deterministically() {
        use super::mapper::slugify;

        let s1 = slugify("日本語プロファイル");
        let s2 = slugify("日本語プロファイル");
        let s3 = slugify("한국어 프로필");
        assert!(s1.starts_with("u-"));
        assert_eq!(s1, s2);
        assert_ne!(s1, s3);
    }

    #[test]
    fn trash_indexer_flag_branches_between_radarr_and_sonarr() {
        let cf_json = r#"{
            "trash_id": "flag-freeleech",
            "name": "Freeleech Flag",
            "includeCustomFormatWhenRenaming": false,
            "specifications": [
                {
                    "name": "Flag 8",
                    "implementation": "IndexerFlagSpecification",
                    "negate": false,
                    "required": true,
                    "fields": { "value": 8 }
                }
            ]
        }"#;
        let movie = QualitySyncClient::parse_raw_payload("trash", "movie", cf_json).unwrap();
        let tv = QualitySyncClient::parse_raw_payload("trash", "series", cf_json).unwrap();
        let ParsedRawPayload::CustomFormat(mcf) = movie else { panic!("expected cf") };
        let ParsedRawPayload::CustomFormat(tcf) = tv else { panic!("expected cf") };
        assert_eq!(mcf.conditions[0].condition_type, "indexer_flag");
        assert_eq!(tcf.conditions[0].condition_type, "indexer_flag");
        assert_eq!(mcf.conditions[0].pattern, "PTP_Golden");
        assert_eq!(tcf.conditions[0].pattern, "G_Internal");
    }

    #[test]
    fn profilarr_regex_patterns_lookup_resolves_logical_name() {
        use std::collections::HashMap;
        use super::dto::ProfilarrCustomFormat;
        use super::mapper::convert_profilarr_cf;

        let cf: ProfilarrCustomFormat = serde_saphyr::from_str(
            r#"
name: Resolved Pattern CF
conditions:
  - name: Tier 1
    type: release_group
    pattern: my_logical_group
    negate: false
    required: true
"#,
        )
        .unwrap();
        let patterns = HashMap::from([("my_logical_group".to_string(), "^(?:NTb|FLUX)$".to_string())]);
        let converted = convert_profilarr_cf(&cf, "profilarr:test", &patterns).unwrap();
        assert_eq!(converted.conditions.len(), 1);
        assert_eq!(converted.conditions[0].pattern, "^(?:NTb|FLUX)$");
    }
}
