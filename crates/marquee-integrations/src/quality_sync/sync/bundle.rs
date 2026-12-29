//! Remote TRaSH Guides and Profilarr bundle fetching, truncation, and provider assembly.
//!
//! Owns `QualitySyncClient::fetch_sync_bundle` and provider-specific fetch helpers. Does *not*
//! own HTTP listing/transport (`sync::fetch`) or pure format/profile mapping (`sync::mapper`).
//! Invariants: caps CF, profile, and `regex_patterns` URL lists; clears `etag` on any partial fetch
//! failure (including `regex_patterns`) so transient failures never lock in stale `304` responses.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::{Result, bail};
use futures::stream::StreamExt;

use crate::http::redact_url_secrets;

use super::dto::{
    CatalogKind, ProfilarrCustomFormat, ProfilarrQualityProfile, ProfilarrRegexPattern,
    QualitySyncResult, SourceListing, SyncedCustomFormat, SyncedQualityProfile,
    TrashCustomFormat, TrashQualityProfile,
};
use super::mapper::{
    convert_profilarr_cf, convert_profilarr_profile, convert_trash_cf, convert_trash_profile,
    is_sonarr_media_type, slug_from_url, slugify,
};
use super::{MAX_CUSTOM_FORMAT_URLS, MAX_PROFILE_URLS, QualitySyncClient};

#[derive(Default)]
struct FetchCounters {
    total_attempted: usize,
    fetch_failures: usize,
    cf_fetch_failures: usize,
}

impl QualitySyncClient {
    /// Fetches and converts a full or profile-filtered TRaSH/Profilarr bundle with ETag support.
    /// Clears `etag` whenever any individual file fetch (including `regex_patterns`) fails so
    /// partial runs retry cleanly on the next sync.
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
            mut regex_pattern_urls,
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
        if regex_pattern_urls.len() > MAX_CUSTOM_FORMAT_URLS {
            warnings.push(format!(
                "Truncated regex patterns list from {} to {MAX_CUSTOM_FORMAT_URLS}",
                regex_pattern_urls.len()
            ));
            regex_pattern_urls.truncate(MAX_CUSTOM_FORMAT_URLS);
        }
        if target_profile_urls.len() > MAX_PROFILE_URLS {
            warnings.push(format!(
                "Truncated profiles list from {} to {MAX_PROFILE_URLS}",
                target_profile_urls.len()
            ));
            target_profile_urls.truncate(MAX_PROFILE_URLS);
        }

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

        let mut counters = FetchCounters {
            total_attempted: target_profile_urls.len(),
            ..FetchCounters::default()
        };
        let has_selection = !selected_exact.is_empty();

        let (custom_formats, profiles) = match catalog_kind {
            CatalogKind::Profilarr => {
                self.fetch_profilarr_bundle(
                    allow_github_auth,
                    media_type,
                    is_sonarr,
                    has_selection,
                    target_profile_urls,
                    cf_urls,
                    regex_pattern_urls,
                    &mut counters,
                    &mut warnings,
                )
                .await
            }
            CatalogKind::Trash => {
                self.fetch_trash_bundle(
                    allow_github_auth,
                    media_type,
                    is_sonarr,
                    has_selection,
                    target_profile_urls,
                    cf_urls,
                    &mut counters,
                    &mut warnings,
                )
                .await
            }
        };

        if counters.total_attempted > 0 && counters.fetch_failures == counters.total_attempted {
            bail!(
                "All {} quality sync file requests failed ({})",
                counters.total_attempted,
                warnings.join("; ")
            );
        }
        if counters.fetch_failures > 0 || counters.cf_fetch_failures > 0 {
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

    #[allow(clippy::too_many_arguments)]
    async fn fetch_profilarr_bundle(
        &self,
        allow_github_auth: bool,
        media_type: &str,
        is_sonarr: bool,
        has_selection: bool,
        target_profile_urls: Vec<String>,
        cf_urls: Vec<String>,
        regex_pattern_urls: Vec<String>,
        counters: &mut FetchCounters,
        warnings: &mut Vec<String>,
    ) -> (Vec<SyncedCustomFormat>, Vec<SyncedQualityProfile>) {
        // Fetch shared `regex_patterns/*.yml` library when present so CF conditions referencing
        // pattern names resolve to real regexes instead of matching display names literally.
        let mut regex_patterns = HashMap::new();
        if !regex_pattern_urls.is_empty() && (!has_selection || !target_profile_urls.is_empty()) {
            counters.total_attempted += regex_pattern_urls.len();
            let mut rp_stream = self.fetch_stream(regex_pattern_urls, allow_github_auth);
            while let Some((url, res)) = rp_stream.next().await {
                let safe_url = redact_url_secrets(&url);
                match res {
                    Err(err) => {
                        counters.fetch_failures += 1;
                        counters.cf_fetch_failures += 1;
                        warnings.push(format!(
                            "Failed fetching Profilarr regex pattern {safe_url}: {err}"
                        ));
                    }
                    Ok(txt) => {
                        if let Ok(pat) = serde_saphyr::from_str::<ProfilarrRegexPattern>(&txt)
                            && !pat.name.trim().is_empty()
                            && !pat.pattern.trim().is_empty()
                        {
                            regex_patterns
                                .insert(pat.name.trim().to_ascii_lowercase(), pat.pattern);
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
                    counters.fetch_failures += 1;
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
        if !has_selection || !parsed_profiles.is_empty() {
            counters.total_attempted += cf_urls.len();
            let mut cf_stream = self.fetch_stream(cf_urls, allow_github_auth);
            while let Some((url, res)) = cf_stream.next().await {
                let safe_url = redact_url_secrets(&url);
                match res {
                    Err(err) => {
                        counters.fetch_failures += 1;
                        counters.cf_fetch_failures += 1;
                        warnings.push(format!("Failed fetching Profilarr CF {safe_url}: {err}"));
                    }
                    Ok(txt) => {
                        match serde_saphyr::from_str::<ProfilarrCustomFormat>(&txt) {
                            Ok(cf) => {
                                let lower = cf.name.to_ascii_lowercase();
                                if !has_selection || needed_cf_names.contains(&lower) {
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
        let profiles = if counters.cf_fetch_failures > 0 && !parsed_profiles.is_empty() {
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

    #[allow(clippy::too_many_arguments)]
    async fn fetch_trash_bundle(
        &self,
        allow_github_auth: bool,
        media_type: &str,
        is_sonarr: bool,
        has_selection: bool,
        target_profile_urls: Vec<String>,
        cf_urls: Vec<String>,
        counters: &mut FetchCounters,
        warnings: &mut Vec<String>,
    ) -> (Vec<SyncedCustomFormat>, Vec<SyncedQualityProfile>) {
        let mut parsed_profiles = Vec::new();
        let mut needed_trash_ids = BTreeSet::new();
        let mut needed_cf_names = BTreeSet::new();
        let mut prof_stream = self.fetch_stream(target_profile_urls, allow_github_auth);
        while let Some((url, res)) = prof_stream.next().await {
            let safe_url = redact_url_secrets(&url);
            match res {
                Err(err) => {
                    counters.fetch_failures += 1;
                    warnings.push(format!("Failed fetching TRaSH profile {safe_url}: {err}"));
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

        if !has_selection || !parsed_profiles.is_empty() {
            counters.total_attempted += cf_urls.len();
            let mut cf_stream = self.fetch_stream(cf_urls, allow_github_auth);
            while let Some((url, res)) = cf_stream.next().await {
                let safe_url = redact_url_secrets(&url);
                match res {
                    Err(err) => {
                        counters.fetch_failures += 1;
                        counters.cf_fetch_failures += 1;
                        warnings.push(format!("Failed fetching TRaSH CF {safe_url}: {err}"));
                    }
                    Ok(txt) => {
                        match serde_json::from_str::<TrashCustomFormat>(&txt) {
                            Ok(cf) => {
                                let lower = cf.name.to_ascii_lowercase();
                                if !has_selection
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

        let profiles = if counters.cf_fetch_failures > 0 && !parsed_profiles.is_empty() {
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
}
