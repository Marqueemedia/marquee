//! Quality profile sync source CRUD, encrypted GitHub token management, bundle apply, and job handler.
//!
//! Owns `QualityService` sync-source CRUD, `apply_sync_bundle`, `import_raw_payload`, and
//! `ProfileSyncJobHandler`. Does *not* own read-side delta prefiltering (`sync::prefilter`)
//! or transactional upsert/recompute helpers (`sync::apply`).
//! Invariants: remote TRaSH/Profilarr HTTP fetches run outside DB transactions; `apply_sync_bundle`
//! prefilters unchanged rows on `ReadDb` before acquiring the write lock for actual deltas.

mod apply;
mod prefilter;

use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use chrono::Utc;
use marquee_db::entities::{custom_formats, profile_sync_sources};
use marquee_domain::ProfileSyncSourceId;
use marquee_domain::quality::BadGroupsFeed;
use marquee_integrations::http::{redact_urls_in_text, reject_cloud_metadata_url};
use marquee_integrations::quality_sync::{
    BadGroupsFeedOverrides, ParsedRawPayload, QualitySyncClient, QualitySyncResult,
    SyncedQualityProfile, fetch_bad_groups_feed_with_resilience,
};
use sea_orm::{ActiveModelTrait, EntityTrait, QueryOrder, Set};
use secrecy::SecretString;
use serde_json::json;

use super::QualityService;
use super::types::{
    CatalogImportSummary, CatalogProfileEntryView, ProfileSyncSourceView,
    SaveProfileSyncSourceInput, SyncApplySummary,
};
use super::validation::{validate_catalog_target, validate_sync_source_input};
use crate::error::CoreError;
use crate::jobs::{JobContext, JobHandler};

use self::apply::{
    collect_recompute_profile_ids_in_tx, model_to_sync_source_view, normalize_sync_source_col,
    parse_trash_scores, record_sync_source_outcome_in_tx, serialize_selected_profiles,
    upsert_synced_custom_formats_in_tx, upsert_synced_profiles_in_tx,
};
use self::prefilter::prefilter_sync_bundle_on_read;

pub const CONFIG_KEY_QUALITY_GITHUB_TOKEN: &str = "settings.quality.github_token";
const QUALITY_GITHUB_TOKEN_SCHEMA_VERSION: i32 = 1;

impl QualityService {
    /// Retrieve the optional encrypted GitHub Personal Access Token used for TRaSH/Profilarr syncs.
    pub async fn get_quality_github_token(&self) -> Result<Option<SecretString>, CoreError> {
        let Some(ref store) = self.config_store else {
            return Ok(None);
        };
        store.get_secret(CONFIG_KEY_QUALITY_GITHUB_TOKEN).await
    }

    /// Return whether an encrypted GitHub token is currently configured (never exposes plaintext).
    pub async fn has_quality_github_token(&self) -> Result<bool, CoreError> {
        Ok(self.get_quality_github_token().await?.is_some())
    }

    /// Save (encrypted via ChaCha20-Poly1305) or clear the GitHub Personal Access Token.
    pub async fn set_quality_github_token(&self, token: Option<&str>) -> Result<bool, CoreError> {
        let Some(ref store) = self.config_store else {
            return Err(CoreError::Internal(anyhow::anyhow!(
                "ConfigStore is not configured on QualityService"
            )));
        };
        match token.map(str::trim).filter(|s| !s.is_empty()) {
            Some(clean) => {
                if clean.len() > 512 || clean.chars().any(char::is_control) {
                    return Err(CoreError::validation(
                        "github_token must be at most 512 characters and contain no control characters",
                        Some("github_token"),
                    ));
                }
                let secret = SecretString::from(clean.to_string());
                store
                    .set_secret(
                        CONFIG_KEY_QUALITY_GITHUB_TOKEN,
                        &secret,
                        QUALITY_GITHUB_TOKEN_SCHEMA_VERSION,
                    )
                    .await?;
                Ok(true)
            }
            None => {
                store.delete(CONFIG_KEY_QUALITY_GITHUB_TOKEN).await?;
                Ok(false)
            }
        }
    }

    pub async fn list_sync_sources(&self) -> Result<Vec<ProfileSyncSourceView>, CoreError> {
        let rows = profile_sync_sources::Entity::find()
            .order_by_asc(profile_sync_sources::Column::Name)
            .all(self.db.read().conn())
            .await?;
        Ok(rows.into_iter().map(model_to_sync_source_view).collect())
    }

    pub async fn create_sync_source(
        &self,
        input: SaveProfileSyncSourceInput,
    ) -> Result<ProfileSyncSourceView, CoreError> {
        let clean = validate_sync_source_input(input)?;
        let selected_json = serialize_selected_profiles(&clean.selected_profiles)?;
        let now = Utc::now().fixed_offset();

        let saved = self
            .db
            .write_tx(|tx| {
                let clean = clean.clone();
                let selected_json = selected_json.clone();
                Box::pin(async move {
                    profile_sync_sources::ActiveModel {
                        name: Set(clean.name),
                        kind: Set(clean.kind),
                        repo_url: Set(clean.repo_url),
                        branch: Set(clean.branch),
                        media_type: Set(clean.media_type),
                        enabled: Set(clean.enabled),
                        selected_profiles_json: Set(selected_json),
                        last_etag: Set(None),
                        sync_policy: Set(clean.sync_policy),
                        last_synced_at: Set(None),
                        last_status: Set(None),
                        last_error: Set(None),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(CoreError::from)
                })
            })
            .await?;

        Ok(model_to_sync_source_view(saved))
    }

    pub async fn update_sync_source(
        &self,
        id: ProfileSyncSourceId,
        input: SaveProfileSyncSourceInput,
    ) -> Result<ProfileSyncSourceView, CoreError> {
        let clean = validate_sync_source_input(input)?;
        let selected_json = serialize_selected_profiles(&clean.selected_profiles)?;
        let now = Utc::now().fixed_offset();

        let saved = self
            .db
            .write_tx(|tx| {
                let clean = clean.clone();
                let selected_json = selected_json.clone();
                Box::pin(async move {
                    let Some(existing) = profile_sync_sources::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Profile sync source {} not found",
                            id.as_i64()
                        )));
                    };
                    let invalidates_etag = existing.kind != clean.kind
                        || existing.repo_url != clean.repo_url
                        || existing.branch != clean.branch
                        || existing.media_type != clean.media_type
                        || existing.selected_profiles_json != selected_json
                        || existing.sync_policy != clean.sync_policy;
                    let mut active: profile_sync_sources::ActiveModel = existing.into();
                    active.name = Set(clean.name);
                    active.kind = Set(clean.kind);
                    active.repo_url = Set(clean.repo_url);
                    active.branch = Set(clean.branch);
                    active.media_type = Set(clean.media_type);
                    active.enabled = Set(clean.enabled);
                    active.selected_profiles_json = Set(selected_json);
                    active.sync_policy = Set(clean.sync_policy);
                    if invalidates_etag {
                        active.last_etag = Set(None);
                    }
                    active.updated_at = Set(now);
                    active.update(tx).await.map_err(CoreError::from)
                })
            })
            .await?;

        Ok(model_to_sync_source_view(saved))
    }

    pub async fn delete_sync_source(&self, id: ProfileSyncSourceId) -> Result<(), CoreError> {
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let res = profile_sync_sources::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Profile sync source {} not found",
                            id.as_i64()
                        )));
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await
    }

    /// Persist a fetched TRaSH/Profilarr sync bundle transactionally (custom formats, profiles,
    /// tier items, format score mappings, and optional sync source status), invalidating the
    /// compiled ruleset cache and scheduling cutoff recomputation jobs for updated profiles.
    ///
    /// Pre-loads existing synced records on `ReadDb` outside any write transaction and filters
    /// out unchanged no-op rows so periodic syncs hold the SQLite write lock only for actual deltas.
    pub async fn apply_sync_bundle(
        &self,
        source_id: Option<ProfileSyncSourceId>,
        bundle: &QualitySyncResult,
    ) -> Result<SyncApplySummary, CoreError> {
        let now = Utc::now().fixed_offset();

        if bundle.skipped_not_modified {
            if let Some(src_id) = source_id {
                let warnings = bundle.warnings.clone();
                let etag = bundle.etag.clone();
                self.db
                    .write_tx(|tx| {
                        let warnings = warnings.clone();
                        let etag = etag.clone();
                        Box::pin(async move {
                            record_sync_source_outcome_in_tx(
                                tx,
                                src_id,
                                &warnings,
                                etag.as_deref(),
                                true,
                                now,
                            )
                            .await
                        })
                    })
                    .await?;
            }
            return Ok(SyncApplySummary {
                custom_formats_upserted: 0,
                profiles_upserted: 0,
                recompute_job_ids: Vec::new(),
                warnings: bundle.warnings.clone(),
            });
        }

        let sync_policy = if let Some(src_id) = source_id {
            profile_sync_sources::Entity::find_by_id(src_id.as_i64())
                .one(self.db.read().conn())
                .await?
                .map(|m| m.sync_policy)
                .unwrap_or_else(|| "overwrite".to_string())
        } else {
            "overwrite".to_string()
        };

        // 1. Pre-load existing state on ReadDb outside write_tx and filter out unchanged rows.
        let plan =
            prefilter_sync_bundle_on_read(self.db.read().conn(), bundle, &sync_policy).await?;

        let mut all_warnings = bundle.warnings.clone();
        all_warnings.extend(plan.warnings.clone());

        if plan.cf_delta.is_empty() && plan.profile_delta.is_empty() {
            if let Some(src_id) = source_id {
                let warnings = all_warnings.clone();
                let etag = bundle.etag.clone();
                self.db
                    .write_tx(|tx| {
                        let warnings = warnings.clone();
                        let etag = etag.clone();
                        Box::pin(async move {
                            record_sync_source_outcome_in_tx(
                                tx,
                                src_id,
                                &warnings,
                                etag.as_deref(),
                                false,
                                now,
                            )
                            .await
                        })
                    })
                    .await?;
            }
            return Ok(SyncApplySummary {
                custom_formats_upserted: plan.unchanged_cf_count,
                profiles_upserted: plan.unchanged_profile_count,
                recompute_job_ids: Vec::new(),
                warnings: all_warnings,
            });
        }

        let base_warnings = all_warnings.clone();
        let etag = bundle.etag.clone();
        let (cf_written, written_profile_ids, recompute_ids, final_warnings) = self
            .db
            .write_tx(|tx| {
                let cf_delta = plan.cf_delta.clone();
                let profile_delta = plan.profile_delta.clone();
                let mut ext_id_to_cf_id = plan.ext_id_to_cf_id.clone();
                let mut tx_warnings = base_warnings.clone();
                let sync_policy = sync_policy.clone();
                let etag = etag.clone();
                Box::pin(async move {
                    let (cf_upserted, touched_cf_ids) = if cf_delta.is_empty() {
                        (0usize, Vec::new())
                    } else {
                        upsert_synced_custom_formats_in_tx(
                            tx,
                            cf_delta,
                            &mut ext_id_to_cf_id,
                            &mut tx_warnings,
                            now,
                        )
                        .await?
                    };
                    let profile_ids = if profile_delta.is_empty()
                        || sync_policy.eq_ignore_ascii_case("custom_formats_only")
                    {
                        Vec::new()
                    } else {
                        upsert_synced_profiles_in_tx(
                            tx,
                            profile_delta,
                            &ext_id_to_cf_id,
                            &sync_policy,
                            &mut tx_warnings,
                            now,
                        )
                        .await?
                    };
                    let recompute_ids =
                        collect_recompute_profile_ids_in_tx(tx, &profile_ids, &touched_cf_ids)
                            .await?;
                    if let Some(src_id) = source_id {
                        record_sync_source_outcome_in_tx(
                            tx,
                            src_id,
                            &tx_warnings,
                            etag.as_deref(),
                            false,
                            now,
                        )
                        .await?;
                    }
                    Ok::<_, CoreError>((cf_upserted, profile_ids, recompute_ids, tx_warnings))
                })
            })
            .await?;

        self.invalidate_ruleset();
        let mut recompute_job_ids = Vec::new();
        for pid in &recompute_ids {
            if let Ok(Some(jid)) = self.enqueue_profile_cutoff_recompute(*pid).await {
                recompute_job_ids.push(jid);
            }
        }

        Ok(SyncApplySummary {
            custom_formats_upserted: plan.unchanged_cf_count + cf_written,
            profiles_upserted: plan.unchanged_profile_count + written_profile_ids.len(),
            recompute_job_ids,
            warnings: final_warnings,
        })
    }

    pub async fn record_sync_source_error(&self, id: ProfileSyncSourceId, err: &str) {
        let now = Utc::now().fixed_offset();
        let clean_err = marquee_integrations::http::redact_urls_in_text(err);
        let _ = self
            .db
            .write_tx(|tx| {
                let clean_err = clean_err.clone();
                Box::pin(async move {
                    if let Some(src) = profile_sync_sources::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    {
                        let mut active: profile_sync_sources::ActiveModel = src.into();
                        active.last_synced_at = Set(Some(now));
                        active.last_status = Set(Some("error".to_string()));
                        active.last_error = Set(Some(clean_err));
                        active.updated_at = Set(now);
                        active.update(tx).await?;
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await;
    }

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
        let parsed = QualitySyncClient::parse_raw_payload(kind, media_type, payload)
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

    /// Update the community bad release groups feed source/custom URL and optionally fetch fresh
    /// entries from upstream (using instance-owned HTTP resilience and SSRF validation).
    pub async fn update_bad_groups_feed(
        &self,
        source: &str,
        custom_url: Option<&str>,
        refresh: bool,
    ) -> Result<BadGroupsFeed, CoreError> {
        let source = source.trim().to_ascii_lowercase();
        if !matches!(source.as_str(), "trash" | "dictionarry" | "both" | "custom") {
            return Err(CoreError::validation(
                "source must be 'trash', 'dictionarry', 'both', or 'custom'",
                Some("source"),
            ));
        }
        let validated_custom_url = if source == "custom" {
            Some(validate_bad_groups_custom_url(custom_url)?)
        } else {
            None
        };

        let mut feed = self.get_bad_groups_feed().await?;
        feed.source = source;
        feed.custom_url = validated_custom_url;

        if refresh {
            let (http_factory, http_resilience) = self.require_http()?;
            match fetch_bad_groups_feed_with_resilience(
                http_factory,
                http_resilience,
                &feed.source,
                feed.custom_url.as_deref(),
                BadGroupsFeedOverrides::default(),
            )
            .await
            {
                Ok(res) => {
                    if !res.groups.is_empty() {
                        feed.groups = res.groups;
                    }
                    feed.last_synced_at = Some(Utc::now().to_rfc3339());
                    feed.last_error = if res.warnings.is_empty() {
                        None
                    } else {
                        Some(redact_urls_in_text(&res.warnings.join("; ")))
                    };
                }
                Err(err) => {
                    feed.last_error = Some(redact_urls_in_text(&err.to_string()));
                }
            }
        }
        self.save_bad_groups_feed(&feed).await?;
        Ok(feed)
    }

    /// Re-fetch the configured community bad release groups feed from upstream while guarding
    /// against concurrent source/URL configuration updates.
    pub async fn refresh_bad_groups_feed(&self) -> Result<BadGroupsFeed, CoreError> {
        let (http_factory, http_resilience) = self.require_http()?;
        let initial = self.get_bad_groups_feed().await?;
        let fetch_res = fetch_bad_groups_feed_with_resilience(
            http_factory,
            http_resilience,
            &initial.source,
            initial.custom_url.as_deref(),
            BadGroupsFeedOverrides::default(),
        )
        .await;

        // Re-read current config so a concurrent update cannot be clobbered.
        let mut feed = self.get_bad_groups_feed().await?;
        if feed.source != initial.source || feed.custom_url != initial.custom_url {
            return Ok(feed);
        }
        match fetch_res {
            Ok(res) => {
                if !res.groups.is_empty() {
                    feed.groups = res.groups;
                }
                feed.last_synced_at = Some(Utc::now().to_rfc3339());
                feed.last_error = if res.warnings.is_empty() {
                    None
                } else {
                    Some(redact_urls_in_text(&res.warnings.join("; ")))
                };
            }
            Err(err) => {
                feed.last_error = Some(redact_urls_in_text(&err.to_string()));
            }
        }
        self.save_bad_groups_feed(&feed).await?;
        Ok(feed)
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

    fn require_http(
        &self,
    ) -> Result<
        (
            &marquee_integrations::http::HttpClientFactory,
            &marquee_integrations::resilience::HttpResilience,
        ),
        CoreError,
    > {
        let factory = self.http_factory.as_ref().ok_or_else(|| {
            CoreError::Internal(anyhow::anyhow!(
                "HttpClientFactory is not configured on QualityService"
            ))
        })?;
        let resilience = self.http_resilience.as_ref().ok_or_else(|| {
            CoreError::Internal(anyhow::anyhow!(
                "HttpResilience is not configured on QualityService"
            ))
        })?;
        Ok((factory, resilience))
    }

    async fn build_quality_sync_client(&self) -> Result<QualitySyncClient, CoreError> {
        let (http_factory, http_resilience) = self.require_http()?;
        let github_token = self.get_quality_github_token().await.ok().flatten();
        Ok(QualitySyncClient::new(http_factory.clone())
            .with_resilience(http_resilience.clone())
            .with_github_token(github_token))
    }

    /// Resolve TRaSH `formatItems` scores against already-synced DB Custom Formats (using persisted
    /// `trash_scores_json`) and return explicit warnings for any unresolved CFs or missing scores.
    async fn resolve_direct_paste_profile_scores(
        &self,
        profile: &mut SyncedQualityProfile,
    ) -> Result<Vec<String>, CoreError> {
        let existing_cfs = custom_formats::Entity::find()
            .all(self.db.read().conn())
            .await?;

        let mut cf_by_ext: HashMap<String, custom_formats::Model> = HashMap::new();
        let mut cf_by_name: HashMap<String, custom_formats::Model> = HashMap::new();
        for row in existing_cfs {
            if let Some(ref ext) = row.external_id {
                cf_by_ext.insert(format!("{}:{}", row.source, ext), row.clone());
                cf_by_ext.entry(ext.clone()).or_insert_with(|| row.clone());
            }
            cf_by_name.insert(row.name.to_ascii_lowercase(), row);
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
                let matched_cf = cf_by_ext
                    .get(&format!("{source}:{trash_key}"))
                    .or_else(|| cf_by_ext.get(&trash_key))
                    .or_else(|| cf_by_ext.get(tid))
                    .or_else(|| cf_by_name.get(&cf_name.to_ascii_lowercase()));

                let Some(cf_row) = matched_cf else {
                    warnings.push(format!(
                        "Unresolved TRaSH custom format '{cf_name}' ({tid}): import or sync TRaSH Custom Formats first"
                    ));
                    continue;
                };

                let ext_key = cf_row
                    .external_id
                    .clone()
                    .unwrap_or_else(|| trash_key.clone());
                if profile.format_scores.contains_key(&trash_key)
                    || profile.format_scores.contains_key(&ext_key)
                {
                    continue;
                }

                let scores_map = parse_trash_scores(cf_row.trash_scores_json.as_deref());
                if let Some(&score) = scores_map
                    .get(score_set)
                    .or_else(|| scores_map.get("default"))
                {
                    profile.format_scores.insert(ext_key, score);
                } else {
                    warnings.push(format!(
                        "Custom format '{cf_name}' ({tid}) has no stored TRaSH score for score set '{score_set}'"
                    ));
                }
            }
        }

        // Check all explicit format_scores keys so missing DB CFs always emit warnings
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

/// Scheduled and on-demand job handler for `profile_sync` (TRaSH Guides / Profilarr).
pub struct ProfileSyncJobHandler;

fn validate_bad_groups_custom_url(raw: Option<&str>) -> Result<String, CoreError> {
    let trimmed = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::validation(
                "custom_url is required when source is 'custom'",
                Some("custom_url"),
            )
        })?;
    if trimmed.len() > 512 || trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "custom_url must be at most 512 characters and contain no control characters",
            Some("custom_url"),
        ));
    }
    let parsed = url::Url::parse(trimmed).map_err(|_| {
        CoreError::validation(
            "custom_url must be a valid http:// or https:// URL",
            Some("custom_url"),
        )
    })?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(CoreError::validation(
            "custom_url must use http:// or https:// without embedded credentials",
            Some("custom_url"),
        ));
    }
    reject_cloud_metadata_url(trimmed)
        .map_err(|e| CoreError::validation(e.to_string(), Some("custom_url")))?;
    Ok(trimmed.to_string())
}

#[async_trait]
impl JobHandler for ProfileSyncJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<serde_json::Value>, anyhow::Error> {
        let single_id = ctx
            .payload
            .get("sync_source_id")
            .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse::<i64>().ok()));

        let all_sources = ctx.runtime.quality.list_sync_sources().await?;
        let targets: Vec<ProfileSyncSourceView> = if let Some(id) = single_id {
            all_sources
                .into_iter()
                .filter(|s| s.id.as_i64() == id)
                .collect()
        } else {
            all_sources.into_iter().filter(|s| s.enabled).collect()
        };

        if targets.is_empty() {
            return Ok(Some(json!({
                "sources_synced": 0,
                "message": "No enabled profile sync sources to sync",
            })));
        }

        let github_token = ctx
            .runtime
            .quality
            .get_quality_github_token()
            .await
            .ok()
            .flatten();
        let client = QualitySyncClient::new(ctx.runtime.http_factory.clone())
            .with_resilience(ctx.runtime.http_resilience.clone())
            .with_github_token(github_token);
        let total = i32::try_from(targets.len()).unwrap_or(i32::MAX);
        let mut synced = 0usize;
        let mut skipped_not_modified = 0usize;
        let mut formats_total = 0usize;
        let mut profiles_total = 0usize;
        let mut errors: Vec<String> = Vec::new();

        for (idx, src) in targets.into_iter().enumerate() {
            if ctx.cancel.is_cancelled() {
                anyhow::bail!("Profile sync cancelled");
            }
            let cur = i32::try_from(idx).unwrap_or(i32::MAX);
            let _ = ctx
                .report_progress(
                    cur,
                    total,
                    Some(format!("Syncing profile source '{}'", src.name)),
                )
                .await;

            // Honor selected_profiles filter and ETag (304 Not Modified) directly in fetch_sync_bundle.
            match client
                .fetch_sync_bundle(
                    &src.kind,
                    &src.repo_url,
                    &src.branch,
                    &src.media_type,
                    &src.selected_profiles,
                    src.last_etag.as_deref(),
                )
                .await
            {
                Ok(bundle) => match ctx
                    .runtime
                    .quality
                    .apply_sync_bundle(Some(src.id), &bundle)
                    .await
                {
                    Ok(summary) => {
                        synced += 1;
                        if bundle.skipped_not_modified {
                            skipped_not_modified += 1;
                        }
                        formats_total += summary.custom_formats_upserted;
                        profiles_total += summary.profiles_upserted;
                        tracing::info!(
                            source_id = %src.id,
                            source = %src.name,
                            skipped_not_modified = bundle.skipped_not_modified,
                            formats = summary.custom_formats_upserted,
                            profiles = summary.profiles_upserted,
                            "synced profile source"
                        );
                    }
                    Err(err) => {
                        let err_str = err.to_string();
                        ctx.runtime
                            .quality
                            .record_sync_source_error(src.id, &err_str)
                            .await;
                        tracing::warn!(source = %src.name, error = %err_str, "failed applying sync bundle");
                        errors.push(format!("{}: {err_str}", src.name));
                    }
                },
                Err(err) => {
                    let err_str = err.to_string();
                    ctx.runtime
                        .quality
                        .record_sync_source_error(src.id, &err_str)
                        .await;
                    tracing::warn!(source = %src.name, error = %err_str, "failed fetching sync bundle");
                    errors.push(format!("{}: {err_str}", src.name));
                }
            }
        }

        let _ = ctx
            .report_progress(
                total,
                total,
                Some(format!(
                    "Profile sync finished ({synced} source(s), {formats_total} format(s), {profiles_total} profile(s))"
                )),
            )
            .await;

        if synced == 0 && !errors.is_empty() {
            anyhow::bail!("Profile sync failed: {}", errors.join("; "));
        }

        Ok(Some(json!({
            "sources_synced": synced,
            "skipped_not_modified": skipped_not_modified,
            "custom_formats_upserted": formats_total,
            "profiles_upserted": profiles_total,
            "errors": errors,
            "message": format!("Synced {synced} profile source(s)"),
        })))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use marquee_domain::quality::{FormatCondition, QualityTierConfig};
    use marquee_integrations::quality_sync::{SyncedCustomFormat, SyncedQualityProfile};

    use super::*;
    use crate::events::EventBus;
    use crate::jobs::JobEngine;

    fn sample_bundle(score: i32, desc: &str) -> QualitySyncResult {
        QualitySyncResult {
            kind: "trash".to_string(),
            skipped_not_modified: false,
            etag: Some("\"v1\"".to_string()),
            custom_formats: vec![SyncedCustomFormat {
                external_id: "trash:cf-hdr".to_string(),
                name: "HDR10+".to_string(),
                description: Some(desc.to_string()),
                include_when_renaming: false,
                conditions: vec![FormatCondition {
                    name: "HDR10+".to_string(),
                    condition_type: "hdr".to_string(),
                    pattern: "HDR10\\+".to_string(),
                    negate: false,
                    required: true,
                }],
                source: "trash".to_string(),
                trash_scores: BTreeMap::from([
                    ("default".to_string(), 600),
                    ("sqp-1".to_string(), 1200),
                ]),
            }],
            profiles: vec![SyncedQualityProfile {
                external_id: "trash:prof-4k".to_string(),
                external_slug: Some("uhd-bluray-web".to_string()),
                name: "TRaSH 4K".to_string(),
                media_type: "movies".to_string(),
                upgrade_allowed: true,
                cutoff_quality: "Bluray-2160p".to_string(),
                min_format_score: 0,
                cutoff_format_score: 500,
                min_upgrade_increment: 1,
                qualities: vec![QualityTierConfig {
                    name: "Bluray-2160p".to_string(),
                    allowed: true,
                    min_mb_per_min: None,
                    max_mb_per_min: None,
                    preferred_mb_per_min: None,
                    group: None,
                }],
                format_scores: BTreeMap::from([("trash:cf-hdr".to_string(), score)]),
                source: "trash".to_string(),
                trash_score_set: None,
                format_items: BTreeMap::new(),
            }],
            warnings: vec![],
        }
    }

    #[tokio::test]
    async fn apply_sync_bundle_skips_unchanged_noop_updates_and_writes_only_deltas() {
        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
        let jobs = JobEngine::new(db.clone(), EventBus::new());
        let quality = QualityService::new(db.clone()).with_jobs(jobs);

        let src = quality
            .create_sync_source(SaveProfileSyncSourceInput {
                name: "TRaSH Sync".to_string(),
                kind: "trash".to_string(),
                repo_url: "https://github.com/TRaSH-Guides/Guides".to_string(),
                branch: "master".to_string(),
                media_type: "movies".to_string(),
                enabled: true,
                selected_profiles: vec!["uhd-bluray-web".to_string()],
                sync_policy: "overwrite".to_string(),
            })
            .await
            .unwrap();
        assert_eq!(src.selected_profiles, vec!["uhd-bluray-web"]);
        assert_eq!(src.sync_policy, "overwrite");

        let bundle = sample_bundle(1000, "Initial HDR10+");
        let first = quality
            .apply_sync_bundle(Some(src.id), &bundle)
            .await
            .unwrap();
        assert_eq!(first.custom_formats_upserted, 1);
        assert_eq!(first.profiles_upserted, 1);
        assert_eq!(first.recompute_job_ids.len(), 1);

        let cf_after_first = quality
            .list_custom_formats()
            .await
            .unwrap()
            .into_iter()
            .find(|c| c.external_id.as_deref() == Some("trash:cf-hdr"))
            .unwrap();
        let prof_after_first = quality
            .list_profiles()
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.external_id.as_deref() == Some("trash:prof-4k"))
            .unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(15)).await;

        // Re-applying identical bundle must skip CF & profile writes (timestamps unchanged, no recompute jobs).
        let noop = quality
            .apply_sync_bundle(Some(src.id), &bundle)
            .await
            .unwrap();
        assert_eq!(noop.custom_formats_upserted, 1);
        assert_eq!(noop.profiles_upserted, 1);
        assert!(
            noop.recompute_job_ids.is_empty(),
            "unchanged sync must not enqueue cutoff recomputation jobs"
        );

        let cf_after_noop = quality
            .list_custom_formats()
            .await
            .unwrap()
            .into_iter()
            .find(|c| c.external_id.as_deref() == Some("trash:cf-hdr"))
            .unwrap();
        let prof_after_noop = quality
            .list_profiles()
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.external_id.as_deref() == Some("trash:prof-4k"))
            .unwrap();
        assert_eq!(cf_after_noop.updated_at, cf_after_first.updated_at);
        assert_eq!(prof_after_noop.updated_at, prof_after_first.updated_at);

        tokio::time::sleep(std::time::Duration::from_millis(15)).await;

        // Changing ONLY the profile score must update the profile without rewriting the unchanged CF.
        let score_changed = sample_bundle(1500, "Initial HDR10+");
        let delta_prof = quality
            .apply_sync_bundle(Some(src.id), &score_changed)
            .await
            .unwrap();
        assert_eq!(delta_prof.custom_formats_upserted, 1);
        assert_eq!(delta_prof.profiles_upserted, 1);
        assert_eq!(delta_prof.recompute_job_ids.len(), 1);

        let cf_after_prof_delta = quality
            .list_custom_formats()
            .await
            .unwrap()
            .into_iter()
            .find(|c| c.external_id.as_deref() == Some("trash:cf-hdr"))
            .unwrap();
        let prof_after_prof_delta = quality
            .list_profiles()
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.external_id.as_deref() == Some("trash:prof-4k"))
            .unwrap();
        assert_eq!(cf_after_prof_delta.updated_at, cf_after_first.updated_at);
        assert!(prof_after_prof_delta.updated_at > prof_after_first.updated_at);
        assert_eq!(
            prof_after_prof_delta
                .format_scores
                .get(&cf_after_first.id)
                .copied(),
            Some(1500)
        );
        assert_eq!(
            prof_after_prof_delta.external_slug.as_deref(),
            Some("uhd-bluray-web")
        );

        let src_after = quality
            .list_sync_sources()
            .await
            .unwrap()
            .into_iter()
            .find(|s| s.id == src.id)
            .unwrap();
        assert_eq!(src_after.last_etag.as_deref(), Some("\"v1\""));
    }

    #[tokio::test]
    async fn sync_policies_etag_304_direct_paste_format_items_and_github_token_work() {
        use std::sync::Arc;
        use secrecy::ExposeSecret;
        use crate::config_store::ConfigStore;
        use crate::crypto::SecretKey;

        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
        let store = ConfigStore::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));
        let quality = QualityService::new(db).with_config_store(store);

        // 1. Encrypted GitHub token round-trip
        assert!(!quality.has_quality_github_token().await.unwrap());
        assert!(
            quality
                .set_quality_github_token(Some("ghp_secret_123"))
                .await
                .unwrap()
        );
        assert!(quality.has_quality_github_token().await.unwrap());
        assert_eq!(
            quality
                .get_quality_github_token()
                .await
                .unwrap()
                .unwrap()
                .expose_secret(),
            "ghp_secret_123"
        );
        assert!(!quality.set_quality_github_token(None).await.unwrap());
        assert!(!quality.has_quality_github_token().await.unwrap());

        // 2. Sync policy `preserve_local_scores` keeps local scores on existing profiles
        let src = quality
            .create_sync_source(SaveProfileSyncSourceInput {
                name: "TRaSH Preserve".to_string(),
                kind: "trash".to_string(),
                repo_url: "https://github.com/TRaSH-Guides/Guides".to_string(),
                branch: "master".to_string(),
                media_type: "movie".to_string(),
                enabled: true,
                selected_profiles: vec![],
                sync_policy: "preserve_local_scores".to_string(),
            })
            .await
            .unwrap();

        let initial = sample_bundle(1000, "HDR10+");
        quality
            .apply_sync_bundle(Some(src.id), &initial)
            .await
            .unwrap();

        let cf_id = quality
            .list_custom_formats()
            .await
            .unwrap()
            .into_iter()
            .find(|c| c.external_id.as_deref() == Some("trash:cf-hdr"))
            .unwrap()
            .id;

        // Re-apply with upstream score 2222 under `preserve_local_scores` -> stays 1000!
        let upstream_changed = sample_bundle(2222, "HDR10+");
        quality
            .apply_sync_bundle(Some(src.id), &upstream_changed)
            .await
            .unwrap();
        let prof = quality
            .list_profiles()
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.external_id.as_deref() == Some("trash:prof-4k"))
            .unwrap();
        assert_eq!(prof.format_scores.get(&cf_id).copied(), Some(1000));

        // 3. Direct paste TRaSH profile resolves `formatItems` via persisted `trash_scores_json`
        //    and emits explicit warning for unresolved CFs.
        let pasted_profile = r#"{
            "trash_id": "pasted-sqp",
            "name": "Pasted SQP-1",
            "cutoff": "Bluray-2160p",
            "trash_score_set": "sqp-1",
            "items": [{ "name": "Bluray-2160p", "allowed": true }],
            "formatItems": {
                "HDR10+": "cf-hdr",
                "Missing CF": "cf-missing"
            }
        }"#;
        let pasted = quality
            .import_raw_payload("trash", "movie", pasted_profile)
            .await
            .unwrap();
        assert_eq!(pasted.profiles_upserted, 1);
        assert!(
            pasted.warnings.iter().any(|w| w.contains("Missing CF")),
            "unresolved formatItems must emit explicit warnings: {:?}",
            pasted.warnings
        );
        let pasted_prof = quality
            .list_profiles()
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.external_id.as_deref() == Some("trash:pasted-sqp"))
            .unwrap();
        assert_eq!(
            pasted_prof.format_scores.get(&cf_id).copied(),
            Some(1200),
            "formatItems must resolve sqp-1 score from persisted trash_scores_json"
        );

        // 4. `skipped_not_modified` (304) preserves ETag and performs 0 upserts
        let not_mod = QualitySyncResult {
            kind: "trash".to_string(),
            skipped_not_modified: true,
            etag: Some("\"v1\"".to_string()),
            custom_formats: vec![],
            profiles: vec![],
            warnings: vec![],
        };
        let nm = quality
            .apply_sync_bundle(Some(src.id), &not_mod)
            .await
            .unwrap();
        assert_eq!(nm.custom_formats_upserted, 0);
        assert_eq!(nm.profiles_upserted, 0);
    }
}
