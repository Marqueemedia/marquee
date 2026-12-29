//! Catalog browsing, selective profile import, and direct-paste payload import for quality sync.
//!
//! Owns `list_sync_catalog_profiles`, `import_sync_catalog_profiles`, `import_raw_payload`, and
//! `resolve_direct_paste_profile_scores`. Does *not* own transactional apply (`sync::mod`) or
//! scheduled job execution (`sync::job`).
//! Invariant: `resolve_direct_paste_profile_scores` orders DB reads by `Column::Id` and only
//! resolves `cf_by_name` against rows with `external_id.is_some()` so scores are never silently dropped.

use std::collections::{HashMap, HashSet};

use marquee_db::entities::custom_formats;
use marquee_integrations::http::redact_urls_in_text;
use marquee_integrations::quality_sync::{
    ParsedRawPayload, QualitySyncClient, QualitySyncResult, SyncedQualityProfile,
};
use sea_orm::{EntityTrait, QueryOrder};

use super::apply::{normalize_sync_source_col, parse_trash_scores};
use super::sources::validate_catalog_target;
use crate::error::CoreError;
use crate::quality::QualityService;
use crate::quality::types::{CatalogImportSummary, CatalogProfileEntryView, SyncApplySummary};

const MAX_RAW_IMPORT_PAYLOAD_BYTES: usize = 256 * 1024;

impl QualityService {
    /// Parses and imports a pasted Profilarr YAML or TRaSH JSON custom format or quality profile.
    pub async fn import_raw_payload(
        &self,
        kind: &str,
        media_type: &str,
        payload: &str,
    ) -> Result<SyncApplySummary, CoreError> {
        if payload.trim().is_empty() {
            return Err(CoreError::validation(
                "Paste a Profilarr YAML or TRaSH JSON payload to import",
                Some("payload"),
            ));
        }
        if payload.len() > MAX_RAW_IMPORT_PAYLOAD_BYTES {
            return Err(CoreError::validation(
                "Import payload must not exceed 256 KiB",
                Some("payload"),
            ));
        }
        let kind_owned = kind.to_string();
        let media_type_owned = media_type.to_string();
        let payload_owned = payload.to_string();
        let parsed = tokio::task::spawn_blocking(move || {
            QualitySyncClient::parse_raw_payload(&kind_owned, &media_type_owned, &payload_owned)
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("Raw import parse task panicked: {e}")))?
        .map_err(|e| CoreError::BadRequest(e.to_string()))?;
        let bundle = match parsed {
            ParsedRawPayload::CustomFormat(cf) => QualitySyncResult {
                kind: kind.trim().to_ascii_lowercase(),
                skipped_not_modified: false,
                etag: None,
                custom_formats: vec![cf],
                profiles: Vec::new(),
                warnings: Vec::new(),
            },
            ParsedRawPayload::QualityProfile(mut profile) => {
                let warnings = self
                    .resolve_direct_paste_profile_scores(&mut profile)
                    .await?;
                QualitySyncResult {
                    kind: kind.trim().to_ascii_lowercase(),
                    skipped_not_modified: false,
                    etag: None,
                    custom_formats: Vec::new(),
                    profiles: vec![profile],
                    warnings,
                }
            }
        };
        self.apply_sync_bundle(None, &bundle).await
    }

    /// Fetch available TRaSH Guides / Profilarr profiles from a repository and annotate each
    /// entry with whether a matching profile is already imported locally.
    pub async fn list_sync_catalog_profiles(
        &self,
        kind: &str,
        repo_url: &str,
        branch: &str,
        media_type: &str,
    ) -> Result<Vec<CatalogProfileEntryView>, CoreError> {
        let target = validate_catalog_target(kind, repo_url, branch, media_type)?;
        let client = self.build_quality_sync_client().await?;
        let entries = client
            .list_catalog_profiles(
                &target.kind,
                &target.repo_url,
                &target.branch,
                &target.media_type,
            )
            .await
            .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;

        let existing = self.list_profiles().await?;
        let existing_ext: HashSet<String> = existing
            .iter()
            .filter_map(|p| p.external_id.as_ref().map(|s| s.to_ascii_lowercase()))
            .collect();
        let existing_slugs: HashSet<String> = existing
            .iter()
            .filter_map(|p| p.external_slug.as_ref().map(|s| s.to_ascii_lowercase()))
            .collect();
        let existing_names: HashSet<String> = existing
            .iter()
            .map(|p| p.name.to_ascii_lowercase())
            .collect();

        Ok(entries
            .into_iter()
            .map(|e| {
                let slug_low = e.slug.to_ascii_lowercase();
                let ext_key = format!("{}:{}", e.kind, slug_low).to_ascii_lowercase();
                let already_imported = existing_ext.contains(&ext_key)
                    || existing_ext.contains(&slug_low)
                    || existing_slugs.contains(&slug_low)
                    || existing_names.contains(&e.name.to_ascii_lowercase());
                CatalogProfileEntryView {
                    name: e.name,
                    slug: e.slug,
                    download_url: e.download_url,
                    kind: e.kind,
                    media_type: e.media_type,
                    already_imported,
                }
            })
            .collect())
    }

    /// Selectively fetch and import one or more TRaSH Guides / Profilarr profiles into the DB.
    pub async fn import_sync_catalog_profiles(
        &self,
        kind: &str,
        repo_url: &str,
        branch: &str,
        media_type: &str,
        selected_urls: &[String],
    ) -> Result<CatalogImportSummary, CoreError> {
        let target = validate_catalog_target(kind, repo_url, branch, media_type)?;
        let clean_urls: Vec<String> = selected_urls
            .iter()
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty())
            .collect();
        if clean_urls.is_empty() {
            return Err(CoreError::validation(
                "Select at least one profile to import",
                Some("selected_urls"),
            ));
        }
        let client = self.build_quality_sync_client().await?;
        let bundle = client
            .fetch_sync_bundle(
                &target.kind,
                &target.repo_url,
                &target.branch,
                &target.media_type,
                &clean_urls,
                None,
            )
            .await
            .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;

        let summary = self.apply_sync_bundle(None, &bundle).await?;
        Ok(CatalogImportSummary {
            kind: bundle.kind,
            formats_synced: summary.custom_formats_upserted,
            profiles_synced: summary.profiles_upserted,
            warnings: summary.warnings,
        })
    }

    /// Resolve TRaSH `formatItems` scores against already-synced DB Custom Formats (using persisted
    /// `trash_scores_json`) and return explicit warnings for any unresolved CFs or missing scores.
    async fn resolve_direct_paste_profile_scores(
        &self,
        profile: &mut SyncedQualityProfile,
    ) -> Result<Vec<String>, CoreError> {
        let existing_cfs = custom_formats::Entity::find()
            .order_by_asc(custom_formats::Column::Id)
            .all(self.db.read().conn())
            .await?;

        let mut cf_by_ext: HashMap<String, custom_formats::Model> = HashMap::new();
        let mut cf_by_name_synced: HashMap<String, custom_formats::Model> = HashMap::new();
        let mut local_names: HashSet<String> = HashSet::new();
        for row in existing_cfs {
            if let Some(ref ext) = row.external_id {
                cf_by_ext.insert(format!("{}:{}", row.source, ext), row.clone());
                cf_by_ext.entry(ext.clone()).or_insert_with(|| row.clone());
                cf_by_name_synced
                    .entry(row.name.to_ascii_lowercase())
                    .or_insert(row);
            } else {
                local_names.insert(row.name.to_ascii_lowercase());
            }
        }

        let mut warnings = Vec::new();
        let source = normalize_sync_source_col(&profile.source);

        if profile.source.eq_ignore_ascii_case("trash") && !profile.format_items.is_empty() {
            let score_set = profile
                .trash_score_set
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("default");

            for (cf_name, tid) in &profile.format_items {
                let trash_key = format!("trash:{tid}");
                let name_low = cf_name.to_ascii_lowercase();
                let matched_cf = cf_by_ext
                    .get(&format!("{source}:{trash_key}"))
                    .or_else(|| cf_by_ext.get(&trash_key))
                    .or_else(|| cf_by_ext.get(tid))
                    .or_else(|| cf_by_name_synced.get(&name_low));

                let Some(cf_row) = matched_cf else {
                    if local_names.contains(&name_low) {
                        warnings.push(format!(
                            "Skipped TRaSH custom format '{cf_name}' ({tid}): matching local custom format has no external_id; import or sync TRaSH Custom Formats first"
                        ));
                    } else {
                        warnings.push(format!(
                            "Unresolved TRaSH custom format '{cf_name}' ({tid}): import or sync TRaSH Custom Formats first"
                        ));
                    }
                    continue;
                };

                let ext_key = match cf_row.external_id.clone() {
                    Some(ext) => ext,
                    None => continue,
                };
                if profile.format_scores.contains_key(&trash_key)
                    || profile.format_scores.contains_key(&ext_key)
                {
                    continue;
                }

                let scores_map = parse_trash_scores(cf_row.trash_scores_json.as_deref());
                if let Some(&score) = scores_map
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(score_set))
                    .map(|(_, v)| v)
                    .or_else(|| {
                        scores_map
                            .iter()
                            .find(|(k, _)| k.eq_ignore_ascii_case("default"))
                            .map(|(_, v)| v)
                    })
                {
                    profile.format_scores.insert(ext_key, score);
                } else {
                    warnings.push(format!(
                        "Custom format '{cf_name}' ({tid}) has no stored TRaSH score for score set '{score_set}'"
                    ));
                }
            }
        }

        let mut unresolved_keys = Vec::new();
        for ext_key in profile.format_scores.keys() {
            let found = cf_by_ext.contains_key(&format!("{source}:{ext_key}"))
                || cf_by_ext.contains_key(ext_key);
            if !found {
                unresolved_keys.push(ext_key.clone());
            }
        }
        for key in unresolved_keys {
            warnings.push(format!(
                "Unresolved custom format score reference '{key}': import matching Custom Formats first"
            ));
        }

        Ok(warnings)
    }
}
