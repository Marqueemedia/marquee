use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use async_trait::async_trait;
use chrono::{DateTime, FixedOffset, Utc};
use marquee_db::entities::{
    custom_formats, profile_sync_sources, quality_profile_format_scores, quality_profile_items,
    quality_profiles,
};
use marquee_domain::quality::QualityTierConfig;
use marquee_domain::{
    CustomFormatId, ProfileMode, ProfileSyncSourceId, QualityProfileId, VirtualMediaType,
};
use marquee_integrations::quality_sync::{
    ParsedRawPayload, QualitySyncClient, QualitySyncResult, SyncedCustomFormat,
    SyncedQualityProfile,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, Set,
};
use secrecy::SecretString;
use serde_json::json;

use super::QualityService;
use super::profiles::replace_profile_children;
use super::types::{ProfileSyncSourceView, SaveProfileSyncSourceInput, SyncApplySummary};
use super::validation::{sanitize_tiers, validate_sync_source_input};
use crate::error::CoreError;
use crate::jobs::{JobContext, JobHandler};

pub const CONFIG_KEY_QUALITY_GITHUB_TOKEN: &str = "settings.quality.github_token";
const QUALITY_GITHUB_TOKEN_SCHEMA_VERSION: i32 = 1;

fn serialize_selected_profiles(selected: &[String]) -> Result<Option<String>, CoreError> {
    if selected.is_empty() {
        Ok(None)
    } else {
        serde_json::to_string(selected)
            .map(Some)
            .map_err(|e| CoreError::Internal(e.into()))
    }
}

fn parse_selected_profiles(raw: Option<&str>) -> Vec<String> {
    raw.and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
        .unwrap_or_default()
}

fn serialize_trash_scores(scores: &BTreeMap<String, i32>) -> Result<Option<String>, CoreError> {
    if scores.is_empty() {
        Ok(None)
    } else {
        serde_json::to_string(scores)
            .map(Some)
            .map_err(|e| CoreError::Internal(e.into()))
    }
}

fn parse_trash_scores(raw: Option<&str>) -> BTreeMap<String, i32> {
    raw.and_then(|s| serde_json::from_str::<BTreeMap<String, i32>>(s).ok())
        .unwrap_or_default()
}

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

struct SyncDeltaPlan {
    cf_delta: Vec<SyncedCustomFormat>,
    unchanged_cf_count: usize,
    profile_delta: Vec<SyncedQualityProfile>,
    unchanged_profile_count: usize,
    ext_id_to_cf_id: HashMap<String, i64>,
    warnings: Vec<String>,
}

fn opt_f64_eq(a: Option<f64>, b: Option<f64>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

fn tiers_match_models(
    existing: &[quality_profile_items::Model],
    incoming: &[QualityTierConfig],
) -> bool {
    if existing.len() != incoming.len() {
        return false;
    }
    existing.iter().zip(incoming.iter()).all(|(m, q)| {
        m.quality_name == q.name
            && m.group_name == q.group
            && m.allowed == q.allowed
            && opt_f64_eq(m.min_mb_per_min, q.min_mb_per_min)
            && opt_f64_eq(m.max_mb_per_min, q.max_mb_per_min)
    })
}

async fn prefilter_sync_bundle_on_read(
    read_conn: &sea_orm::DatabaseConnection,
    bundle: &QualitySyncResult,
    sync_policy: &str,
) -> Result<SyncDeltaPlan, CoreError> {
    let existing_cfs = custom_formats::Entity::find().all(read_conn).await?;
    let mut ext_id_to_cf_id: HashMap<String, i64> = HashMap::new();
    let mut cf_by_source_ext: HashMap<(String, String), custom_formats::Model> = HashMap::new();
    let mut cf_by_source_name: HashMap<(String, String), custom_formats::Model> = HashMap::new();
    let mut cf_names_in_use: HashSet<String> = HashSet::new();
    for row in existing_cfs {
        cf_names_in_use.insert(row.name.clone());
        if let Some(ref ext) = row.external_id {
            ext_id_to_cf_id.insert(format!("{}:{}", row.source, ext), row.id);
            ext_id_to_cf_id.entry(ext.clone()).or_insert(row.id);
            cf_by_source_ext.insert((row.source.clone(), ext.clone()), row.clone());
        }
        cf_by_source_name.insert((row.source.clone(), row.name.clone()), row);
    }

    let mut cf_delta = Vec::new();
    let mut unchanged_cf_count = 0usize;
    let mut pending_new_cf_ext_keys: HashSet<String> = HashSet::new();
    let mut plan_warnings: Vec<String> = Vec::new();
    let sentinel_ts = Utc::now().fixed_offset();

    for cf in &bundle.custom_formats {
        let raw_name = cf.name.trim();
        if raw_name.is_empty() {
            continue;
        }
        let name = truncate_chars(raw_name, 128);
        let source = normalize_sync_source_col(&cf.source);
        let cond_json =
            serde_json::to_string(&cf.conditions).map_err(|e| CoreError::Internal(e.into()))?;
        let trash_scores_json = serialize_trash_scores(&cf.trash_scores)?;
        let ext_opt = (!cf.external_id.trim().is_empty())
            .then(|| truncate_chars(cf.external_id.trim(), 128));

        let matched = ext_opt
            .as_ref()
            .and_then(|ext| cf_by_source_ext.get(&(source.clone(), ext.clone())).cloned())
            .or_else(|| cf_by_source_name.get(&(source.clone(), name.clone())).cloned());

        if let Some(existing) = matched {
            let mut effective_name = name.clone();
            if effective_name != existing.name && cf_names_in_use.contains(&effective_name) {
                effective_name = existing.name.clone();
            }

            let is_unchanged = existing.id != 0
                && existing.name == effective_name
                && existing.description == cf.description
                && existing.include_when_renaming == cf.include_when_renaming
                && existing.conditions_json == cond_json
                && existing.source == source
                && existing.external_id == ext_opt
                && existing.trash_scores_json == trash_scores_json;

            if is_unchanged {
                if let Some(ref ext) = ext_opt {
                    ext_id_to_cf_id.insert(format!("{source}:{ext}"), existing.id);
                    ext_id_to_cf_id.insert(ext.clone(), existing.id);
                }
                unchanged_cf_count += 1;
                continue;
            }

            if effective_name != existing.name {
                cf_names_in_use.remove(&existing.name);
                cf_names_in_use.insert(effective_name.clone());
            }
            let updated_sim = custom_formats::Model {
                id: existing.id,
                name: effective_name,
                description: cf.description.clone(),
                include_when_renaming: cf.include_when_renaming,
                conditions_json: cond_json,
                source: source.clone(),
                external_id: ext_opt.clone(),
                trash_scores_json,
                created_at: existing.created_at,
                updated_at: sentinel_ts,
            };
            cf_by_source_name.insert(
                (source.clone(), updated_sim.name.clone()),
                updated_sim.clone(),
            );
            if let Some(ref ext) = ext_opt {
                if updated_sim.id != 0 {
                    ext_id_to_cf_id.insert(format!("{source}:{ext}"), updated_sim.id);
                    ext_id_to_cf_id.insert(ext.clone(), updated_sim.id);
                }
                cf_by_source_ext.insert((source, ext.clone()), updated_sim);
            }
            cf_delta.push(cf.clone());
        } else {
            let effective_name = if cf_names_in_use.contains(&name) {
                let candidate = disambiguate_sync_name(&name, &source, 128);
                if cf_names_in_use.contains(&candidate) {
                    plan_warnings.push(format!(
                        "Skipped custom format '{name}': both '{name}' and '{candidate}' already exist"
                    ));
                    continue;
                }
                candidate
            } else {
                name.clone()
            };
            cf_names_in_use.insert(effective_name.clone());
            let inserted_sim = custom_formats::Model {
                id: 0,
                name: effective_name,
                description: cf.description.clone(),
                include_when_renaming: cf.include_when_renaming,
                conditions_json: cond_json,
                source: source.clone(),
                external_id: ext_opt.clone(),
                trash_scores_json,
                created_at: sentinel_ts,
                updated_at: sentinel_ts,
            };
            cf_by_source_name.insert(
                (source.clone(), inserted_sim.name.clone()),
                inserted_sim.clone(),
            );
            if let Some(ref ext) = ext_opt {
                pending_new_cf_ext_keys.insert(format!("{source}:{ext}"));
                pending_new_cf_ext_keys.insert(ext.clone());
                cf_by_source_ext.insert((source, ext.clone()), inserted_sim);
            }
            cf_delta.push(cf.clone());
        }
    }

    if bundle.profiles.is_empty() || sync_policy.eq_ignore_ascii_case("custom_formats_only") {
        return Ok(SyncDeltaPlan {
            cf_delta,
            unchanged_cf_count,
            profile_delta: Vec::new(),
            unchanged_profile_count: 0,
            ext_id_to_cf_id,
            warnings: plan_warnings,
        });
    }

    let preserve_local_scores = sync_policy.eq_ignore_ascii_case("preserve_local_scores");

    let existing_profiles = quality_profiles::Entity::find().all(read_conn).await?;
    let existing_items = quality_profile_items::Entity::find()
        .order_by_asc(quality_profile_items::Column::QualityProfileId)
        .order_by_asc(quality_profile_items::Column::Position)
        .all(read_conn)
        .await?;
    let existing_scores = quality_profile_format_scores::Entity::find()
        .all(read_conn)
        .await?;

    let mut items_by_prof: HashMap<i64, Vec<quality_profile_items::Model>> = HashMap::new();
    for item in existing_items {
        items_by_prof
            .entry(item.quality_profile_id)
            .or_default()
            .push(item);
    }

    let mut scores_by_prof: HashMap<i64, BTreeMap<CustomFormatId, i32>> = HashMap::new();
    for score in existing_scores {
        scores_by_prof
            .entry(score.quality_profile_id)
            .or_default()
            .insert(CustomFormatId::new(score.custom_format_id), score.score);
    }

    let mut prof_by_source_ext: HashMap<(String, String), quality_profiles::Model> = HashMap::new();
    let mut prof_by_source_name: HashMap<(String, String), quality_profiles::Model> =
        HashMap::new();
    let mut prof_names_in_use: HashSet<String> = HashSet::new();
    for row in existing_profiles {
        prof_names_in_use.insert(row.name.clone());
        if let Some(ref ext) = row.external_id {
            prof_by_source_ext.insert((row.source.clone(), ext.clone()), row.clone());
        }
        prof_by_source_name.insert((row.source.clone(), row.name.clone()), row);
    }

    let mut profile_delta = Vec::new();
    let mut unchanged_profile_count = 0usize;

    for prof in &bundle.profiles {
        let raw_name = prof.name.trim();
        if raw_name.is_empty() {
            continue;
        }
        let name = truncate_chars(raw_name, 128);
        let source = normalize_sync_source_col(&prof.source);
        let norm_media = normalize_profile_media_type(&prof.media_type);
        let ext_opt = (!prof.external_id.trim().is_empty())
            .then(|| truncate_chars(prof.external_id.trim(), 128));
        let slug_opt = prof
            .external_slug
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| truncate_chars(s, 128));

        let references_pending_new_cf = prof.format_scores.keys().any(|ext_key| {
            pending_new_cf_ext_keys.contains(&format!("{source}:{ext_key}"))
                || pending_new_cf_ext_keys.contains(ext_key)
        });

        let mut clean_scores: BTreeMap<CustomFormatId, i32> = BTreeMap::new();
        for (ext_key, score) in &prof.format_scores {
            let resolved = ext_id_to_cf_id
                .get(&format!("{source}:{ext_key}"))
                .or_else(|| ext_id_to_cf_id.get(ext_key))
                .copied();
            if let Some(cf_id) = resolved {
                clean_scores.insert(CustomFormatId::new(cf_id), *score);
            }
        }

        let clean_qualities = sanitize_tiers(prof.qualities.clone());
        let cutoff_quality = if prof.cutoff_quality.trim().is_empty() {
            "Bluray-1080p".to_string()
        } else {
            truncate_chars(prof.cutoff_quality.trim(), 64)
        };
        let min_upgrade_increment = prof.min_upgrade_increment.max(1);

        let matched = ext_opt
            .as_ref()
            .and_then(|ext| prof_by_source_ext.get(&(source.clone(), ext.clone())).cloned())
            .or_else(|| prof_by_source_name.get(&(source.clone(), name.clone())).cloned());

        if let Some(existing) = matched {
            let mut effective_name = name.clone();
            if effective_name != existing.name && prof_names_in_use.contains(&effective_name) {
                effective_name = existing.name.clone();
            }

            let existing_item_slice = items_by_prof
                .get(&existing.id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let empty_scores = BTreeMap::new();
            let existing_score_map = scores_by_prof.get(&existing.id).unwrap_or(&empty_scores);
            let scores_unchanged = preserve_local_scores
                || (!references_pending_new_cf && *existing_score_map == clean_scores);

            let is_unchanged = existing.id != 0
                && existing.name == effective_name
                && existing.media_type == norm_media.as_str()
                && existing.mode == ProfileMode::Advanced.as_str()
                && existing.upgrade_allowed == prof.upgrade_allowed
                && existing.cutoff_quality == cutoff_quality
                && existing.min_format_score == prof.min_format_score
                && existing.cutoff_format_score == prof.cutoff_format_score
                && existing.min_upgrade_increment == min_upgrade_increment
                && existing.simple_config_json.is_none()
                && existing.source == source
                && existing.external_id == ext_opt
                && existing.external_slug == slug_opt
                && tiers_match_models(existing_item_slice, &clean_qualities)
                && scores_unchanged;

            if is_unchanged {
                unchanged_profile_count += 1;
                continue;
            }

            if effective_name != existing.name {
                prof_names_in_use.remove(&existing.name);
                prof_names_in_use.insert(effective_name.clone());
            }
            let updated_sim = quality_profiles::Model {
                id: 0,
                name: effective_name,
                media_type: norm_media.as_str().to_string(),
                mode: ProfileMode::Advanced.as_str().to_string(),
                upgrade_allowed: prof.upgrade_allowed,
                cutoff_quality,
                min_format_score: prof.min_format_score,
                cutoff_format_score: prof.cutoff_format_score,
                min_upgrade_increment,
                simple_config_json: None,
                source: source.clone(),
                external_id: ext_opt.clone(),
                external_slug: slug_opt.clone(),
                created_at: existing.created_at,
                updated_at: sentinel_ts,
            };
            prof_by_source_name.insert(
                (source.clone(), updated_sim.name.clone()),
                updated_sim.clone(),
            );
            if let Some(ref ext) = ext_opt {
                prof_by_source_ext.insert((source, ext.clone()), updated_sim);
            }
            profile_delta.push(prof.clone());
        } else {
            let effective_name = if prof_names_in_use.contains(&name) {
                let candidate = disambiguate_sync_name(&name, &source, 128);
                if prof_names_in_use.contains(&candidate) {
                    plan_warnings.push(format!(
                        "Skipped profile '{name}': both '{name}' and '{candidate}' already exist"
                    ));
                    continue;
                }
                candidate
            } else {
                name.clone()
            };
            prof_names_in_use.insert(effective_name.clone());
            let inserted_sim = quality_profiles::Model {
                id: 0,
                name: effective_name,
                media_type: norm_media.as_str().to_string(),
                mode: ProfileMode::Advanced.as_str().to_string(),
                upgrade_allowed: prof.upgrade_allowed,
                cutoff_quality,
                min_format_score: prof.min_format_score,
                cutoff_format_score: prof.cutoff_format_score,
                min_upgrade_increment,
                simple_config_json: None,
                source: source.clone(),
                external_id: ext_opt.clone(),
                external_slug: slug_opt.clone(),
                created_at: sentinel_ts,
                updated_at: sentinel_ts,
            };
            prof_by_source_name.insert(
                (source.clone(), inserted_sim.name.clone()),
                inserted_sim.clone(),
            );
            if let Some(ref ext) = ext_opt {
                prof_by_source_ext.insert((source, ext.clone()), inserted_sim);
            }
            profile_delta.push(prof.clone());
        }
    }

    Ok(SyncDeltaPlan {
        cf_delta,
        unchanged_cf_count,
        profile_delta,
        unchanged_profile_count,
        ext_id_to_cf_id,
        warnings: plan_warnings,
    })
}

async fn upsert_synced_custom_formats_in_tx(
    tx: &DatabaseTransaction,
    incoming: Vec<SyncedCustomFormat>,
    ext_id_to_cf_id: &mut HashMap<String, i64>,
    warnings: &mut Vec<String>,
    now: DateTime<FixedOffset>,
) -> Result<(usize, Vec<i64>), CoreError> {
    let existing_cfs = custom_formats::Entity::find().all(tx).await?;
    let mut cf_by_source_ext: HashMap<(String, String), custom_formats::Model> = HashMap::new();
    let mut cf_by_source_name: HashMap<(String, String), custom_formats::Model> = HashMap::new();
    let mut cf_names_in_use: HashSet<String> = HashSet::new();
    for row in existing_cfs {
        cf_names_in_use.insert(row.name.clone());
        if let Some(ref ext) = row.external_id {
            ext_id_to_cf_id.insert(format!("{}:{}", row.source, ext), row.id);
            ext_id_to_cf_id.entry(ext.clone()).or_insert(row.id);
            cf_by_source_ext.insert((row.source.clone(), ext.clone()), row.clone());
        }
        cf_by_source_name.insert((row.source.clone(), row.name.clone()), row);
    }

    let mut cf_upserted = 0usize;
    let mut touched_cf_ids: Vec<i64> = Vec::new();
    for cf in incoming {
        let raw_name = cf.name.trim();
        if raw_name.is_empty() {
            continue;
        }
        let name = truncate_chars(raw_name, 128);
        let source = normalize_sync_source_col(&cf.source);
        let cond_json =
            serde_json::to_string(&cf.conditions).map_err(|e| CoreError::Internal(e.into()))?;
        let trash_scores_json = serialize_trash_scores(&cf.trash_scores)?;
        let ext_opt = (!cf.external_id.trim().is_empty())
            .then(|| truncate_chars(cf.external_id.trim(), 128));

        let matched = ext_opt
            .as_ref()
            .and_then(|ext| cf_by_source_ext.get(&(source.clone(), ext.clone())).cloned())
            .or_else(|| cf_by_source_name.get(&(source.clone(), name.clone())).cloned());

        let (cf_id, saved_model) = if let Some(existing) = matched {
            let mut effective_name = name.clone();
            if effective_name != existing.name && cf_names_in_use.contains(&effective_name) {
                effective_name = existing.name.clone();
            }
            if effective_name != existing.name {
                cf_names_in_use.remove(&existing.name);
                cf_names_in_use.insert(effective_name.clone());
            }
            let mut active: custom_formats::ActiveModel = existing.into();
            active.name = Set(effective_name);
            active.description = Set(cf.description.clone());
            active.include_when_renaming = Set(cf.include_when_renaming);
            active.conditions_json = Set(cond_json);
            active.source = Set(source.clone());
            active.external_id = Set(ext_opt.clone());
            active.trash_scores_json = Set(trash_scores_json);
            active.updated_at = Set(now);
            let saved = active.update(tx).await?;
            (saved.id, saved)
        } else {
            let effective_name = if cf_names_in_use.contains(&name) {
                let candidate = disambiguate_sync_name(&name, &source, 128);
                if cf_names_in_use.contains(&candidate) {
                    warnings.push(format!(
                        "Skipped custom format '{name}': both '{name}' and '{candidate}' already exist"
                    ));
                    continue;
                }
                candidate
            } else {
                name.clone()
            };
            cf_names_in_use.insert(effective_name.clone());
            let saved = custom_formats::ActiveModel {
                name: Set(effective_name),
                description: Set(cf.description.clone()),
                include_when_renaming: Set(cf.include_when_renaming),
                conditions_json: Set(cond_json),
                source: Set(source.clone()),
                external_id: Set(ext_opt.clone()),
                trash_scores_json: Set(trash_scores_json),
                created_at: Set(now),
                updated_at: Set(now),
                ..Default::default()
            }
            .insert(tx)
            .await?;
            (saved.id, saved)
        };

        cf_by_source_name.insert((source.clone(), saved_model.name.clone()), saved_model.clone());
        if let Some(ext) = ext_opt {
            ext_id_to_cf_id.insert(format!("{source}:{ext}"), cf_id);
            ext_id_to_cf_id.insert(ext.clone(), cf_id);
            cf_by_source_ext.insert((source, ext), saved_model);
        }
        touched_cf_ids.push(cf_id);
        cf_upserted += 1;
    }

    Ok((cf_upserted, touched_cf_ids))
}

async fn upsert_synced_profiles_in_tx(
    tx: &DatabaseTransaction,
    incoming: Vec<SyncedQualityProfile>,
    ext_id_to_cf_id: &HashMap<String, i64>,
    sync_policy: &str,
    warnings: &mut Vec<String>,
    now: DateTime<FixedOffset>,
) -> Result<Vec<QualityProfileId>, CoreError> {
    let preserve_local_scores = sync_policy.eq_ignore_ascii_case("preserve_local_scores");
    let existing_profiles = quality_profiles::Entity::find().all(tx).await?;
    let mut prof_by_source_ext: HashMap<(String, String), quality_profiles::Model> = HashMap::new();
    let mut prof_by_source_name: HashMap<(String, String), quality_profiles::Model> =
        HashMap::new();
    let mut prof_names_in_use: HashSet<String> = HashSet::new();
    for row in existing_profiles {
        prof_names_in_use.insert(row.name.clone());
        if let Some(ref ext) = row.external_id {
            prof_by_source_ext.insert((row.source.clone(), ext.clone()), row.clone());
        }
        prof_by_source_name.insert((row.source.clone(), row.name.clone()), row);
    }

    let mut existing_scores_by_prof: HashMap<i64, BTreeMap<CustomFormatId, i32>> = HashMap::new();
    if preserve_local_scores {
        for score in quality_profile_format_scores::Entity::find().all(tx).await? {
            existing_scores_by_prof
                .entry(score.quality_profile_id)
                .or_default()
                .insert(CustomFormatId::new(score.custom_format_id), score.score);
        }
    }

    let mut profile_ids = Vec::with_capacity(incoming.len());
    for prof in incoming {
        let raw_name = prof.name.trim();
        if raw_name.is_empty() {
            continue;
        }
        let name = truncate_chars(raw_name, 128);
        let source = normalize_sync_source_col(&prof.source);
        let norm_media = normalize_profile_media_type(&prof.media_type);
        let ext_opt = (!prof.external_id.trim().is_empty())
            .then(|| truncate_chars(prof.external_id.trim(), 128));
        let slug_opt = prof
            .external_slug
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| truncate_chars(s, 128));

        let matched = ext_opt
            .as_ref()
            .and_then(|ext| prof_by_source_ext.get(&(source.clone(), ext.clone())).cloned())
            .or_else(|| prof_by_source_name.get(&(source.clone(), name.clone())).cloned());

        let mut clean_scores: BTreeMap<CustomFormatId, i32> = BTreeMap::new();
        for (ext_key, score) in &prof.format_scores {
            let resolved = ext_id_to_cf_id
                .get(&format!("{source}:{ext_key}"))
                .or_else(|| ext_id_to_cf_id.get(ext_key))
                .copied();
            if let Some(cf_id) = resolved {
                clean_scores.insert(CustomFormatId::new(cf_id), *score);
            }
        }

        let clean_qualities = sanitize_tiers(prof.qualities);
        let cutoff_quality = if prof.cutoff_quality.trim().is_empty() {
            "Bluray-1080p".to_string()
        } else {
            truncate_chars(prof.cutoff_quality.trim(), 64)
        };

        let (profile_id, saved_prof, scores_to_write) = if let Some(existing) = matched {
            let mut effective_name = name.clone();
            if effective_name != existing.name && prof_names_in_use.contains(&effective_name) {
                effective_name = existing.name.clone();
            }
            if effective_name != existing.name {
                prof_names_in_use.remove(&existing.name);
                prof_names_in_use.insert(effective_name.clone());
            }
            let existing_id = existing.id;
            let mut active: quality_profiles::ActiveModel = existing.into();
            active.name = Set(effective_name);
            active.media_type = Set(norm_media.as_str().to_string());
            active.mode = Set(ProfileMode::Advanced.as_str().to_string());
            active.upgrade_allowed = Set(prof.upgrade_allowed);
            active.cutoff_quality = Set(cutoff_quality);
            active.min_format_score = Set(prof.min_format_score);
            active.cutoff_format_score = Set(prof.cutoff_format_score);
            active.min_upgrade_increment = Set(prof.min_upgrade_increment.max(1));
            active.simple_config_json = Set(None);
            active.source = Set(source.clone());
            active.external_id = Set(ext_opt.clone());
            active.external_slug = Set(slug_opt.clone());
            active.updated_at = Set(now);
            let saved = active.update(tx).await?;
            let final_scores = if preserve_local_scores {
                existing_scores_by_prof
                    .remove(&existing_id)
                    .unwrap_or_default()
            } else {
                clean_scores
            };
            (saved.id, saved, final_scores)
        } else {
            let effective_name = if prof_names_in_use.contains(&name) {
                let candidate = disambiguate_sync_name(&name, &source, 128);
                if prof_names_in_use.contains(&candidate) {
                    warnings.push(format!(
                        "Skipped profile '{name}': both '{name}' and '{candidate}' already exist"
                    ));
                    continue;
                }
                candidate
            } else {
                name.clone()
            };
            prof_names_in_use.insert(effective_name.clone());
            let saved = quality_profiles::ActiveModel {
                name: Set(effective_name),
                media_type: Set(norm_media.as_str().to_string()),
                mode: Set(ProfileMode::Advanced.as_str().to_string()),
                upgrade_allowed: Set(prof.upgrade_allowed),
                cutoff_quality: Set(cutoff_quality),
                min_format_score: Set(prof.min_format_score),
                cutoff_format_score: Set(prof.cutoff_format_score),
                min_upgrade_increment: Set(prof.min_upgrade_increment.max(1)),
                simple_config_json: Set(None),
                source: Set(source.clone()),
                external_id: Set(ext_opt.clone()),
                external_slug: Set(slug_opt.clone()),
                created_at: Set(now),
                updated_at: Set(now),
                ..Default::default()
            }
            .insert(tx)
            .await?;
            (saved.id, saved, clean_scores)
        };

        prof_by_source_name.insert((source.clone(), saved_prof.name.clone()), saved_prof.clone());
        if let Some(ext) = ext_opt {
            prof_by_source_ext.insert((source, ext), saved_prof);
        }

        replace_profile_children(tx, profile_id, &clean_qualities, &scores_to_write).await?;
        profile_ids.push(QualityProfileId::new(profile_id));
    }

    Ok(profile_ids)
}

async fn collect_recompute_profile_ids_in_tx(
    tx: &DatabaseTransaction,
    profile_ids: &[QualityProfileId],
    touched_cf_ids: &[i64],
) -> Result<Vec<QualityProfileId>, CoreError> {
    let mut recompute_set: BTreeSet<i64> = profile_ids.iter().map(|p| p.as_i64()).collect();
    if !touched_cf_ids.is_empty() {
        let ref_rows = quality_profile_format_scores::Entity::find()
            .filter(
                quality_profile_format_scores::Column::CustomFormatId
                    .is_in(touched_cf_ids.iter().copied()),
            )
            .all(tx)
            .await?;
        for row in ref_rows {
            recompute_set.insert(row.quality_profile_id);
        }
    }
    Ok(recompute_set
        .into_iter()
        .map(QualityProfileId::new)
        .collect())
}

async fn record_sync_source_outcome_in_tx(
    tx: &DatabaseTransaction,
    src_id: ProfileSyncSourceId,
    warnings: &[String],
    etag: Option<&str>,
    preserve_existing_etag_when_none: bool,
    now: DateTime<FixedOffset>,
) -> Result<(), CoreError> {
    if let Some(src) = profile_sync_sources::Entity::find_by_id(src_id.as_i64())
        .one(tx)
        .await?
    {
        let mut active: profile_sync_sources::ActiveModel = src.into();
        active.last_synced_at = Set(Some(now));
        active.last_status = Set(Some(
            if warnings.is_empty() { "ok" } else { "warning" }.to_string(),
        ));
        active.last_error = Set(if warnings.is_empty() {
            None
        } else {
            Some(warnings.join("; "))
        });
        if let Some(clean_etag) = etag.map(str::trim).filter(|s| !s.is_empty()) {
            active.last_etag = Set(Some(truncate_chars(clean_etag, 128)));
        } else if !preserve_existing_etag_when_none {
            active.last_etag = Set(None);
        }
        active.updated_at = Set(now);
        active.update(tx).await?;
    }
    Ok(())
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    raw.chars().take(max_chars).collect()
}

fn normalize_sync_source_col(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "trash".to_string()
    } else {
        truncate_chars(trimmed, 32)
    }
}

fn disambiguate_sync_name(name: &str, source: &str, max_chars: usize) -> String {
    let suffix = format!(" ({})", truncate_chars(source, 20));
    let prefix_cap = max_chars.saturating_sub(suffix.chars().count());
    format!("{}{}", truncate_chars(name, prefix_cap), suffix)
}

fn normalize_profile_media_type(raw: &str) -> VirtualMediaType {
    match raw.trim().to_ascii_lowercase().as_str() {
        "movie" | "movies" => VirtualMediaType::Movie,
        "series" | "tv" => VirtualMediaType::Series,
        "anime" => VirtualMediaType::Anime,
        _ => VirtualMediaType::Any,
    }
}

fn model_to_sync_source_view(m: profile_sync_sources::Model) -> ProfileSyncSourceView {
    ProfileSyncSourceView {
        id: ProfileSyncSourceId::new(m.id),
        name: m.name,
        kind: m.kind,
        repo_url: m.repo_url,
        branch: m.branch,
        media_type: m.media_type,
        enabled: m.enabled,
        selected_profiles: parse_selected_profiles(m.selected_profiles_json.as_deref()),
        last_etag: m.last_etag,
        sync_policy: m.sync_policy,
        last_synced_at: m.last_synced_at.map(|ts| ts.with_timezone(&Utc)),
        last_status: m.last_status,
        last_error: m.last_error,
        created_at: m.created_at.with_timezone(&Utc),
        updated_at: m.updated_at.with_timezone(&Utc),
    }
}

/// Scheduled and on-demand job handler for `profile_sync` (TRaSH Guides / Profilarr).
pub struct ProfileSyncJobHandler;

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
    use super::*;
    use crate::events::EventBus;
    use crate::jobs::JobEngine;
    use marquee_db::DbPools;
    use marquee_domain::quality::FormatCondition;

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
                trash_scores: BTreeMap::from([("default".to_string(), 600), ("sqp-1".to_string(), 1200)]),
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
        let db = DbPools::connect_and_migrate("sqlite::memory:").await.unwrap();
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

        let db = DbPools::connect_and_migrate("sqlite::memory:").await.unwrap();
        let store = ConfigStore::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));
        let quality = QualityService::new(db).with_config_store(store);

        // 1. Encrypted GitHub token round-trip
        assert!(!quality.has_quality_github_token().await.unwrap());
        assert!(quality.set_quality_github_token(Some("ghp_secret_123")).await.unwrap());
        assert!(quality.has_quality_github_token().await.unwrap());
        assert_eq!(
            quality.get_quality_github_token().await.unwrap().unwrap().expose_secret(),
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
        quality.apply_sync_bundle(Some(src.id), &initial).await.unwrap();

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
        let nm = quality.apply_sync_bundle(Some(src.id), &not_mod).await.unwrap();
        assert_eq!(nm.custom_formats_upserted, 0);
        assert_eq!(nm.profiles_upserted, 0);
    }
}
