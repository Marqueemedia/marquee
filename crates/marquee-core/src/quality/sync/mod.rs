//! Quality profile sync bundle orchestrator and submodule wiring.
//!
//! Owns `apply_sync_bundle`, `record_sync_source_error`, `require_http`, and
//! `build_quality_sync_client`, re-exporting `CONFIG_KEY_QUALITY_GITHUB_TOKEN` and
//! `ProfileSyncJobHandler`. Does *not* own source CRUD (`sync::sources`), bad-groups feed updates
//! (`sync::bad_groups`), catalog import (`sync::catalog`), delta prefiltering (`sync::prefilter`),
//! or transactional upserts (`sync::apply`). Invariant: serializes per-source syncs via PG TX
//! advisory lock and refreshes `ext_id_to_cf_id` inside `write_tx` before writing profile scores.

mod apply;
mod bad_groups;
mod catalog;
mod job;
mod prefilter;
mod sources;

use chrono::Utc;
use marquee_db::acquire_tx_advisory_locks;
use marquee_db::entities::profile_sync_sources;
use marquee_domain::ProfileSyncSourceId;
use marquee_integrations::http::redact_urls_in_text;
use marquee_integrations::quality_sync::{QualitySyncClient, QualitySyncResult};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};

use super::QualityService;
use super::types::SyncApplySummary;
use crate::error::CoreError;

use self::apply::{
    collect_recompute_profile_ids_in_tx, record_sync_source_outcome_in_tx,
    refresh_ext_id_to_cf_id_in_tx, upsert_synced_custom_formats_in_tx,
    upsert_synced_profiles_in_tx,
};
use self::prefilter::prefilter_sync_bundle_on_read;

pub use self::job::ProfileSyncJobHandler;
pub use self::sources::CONFIG_KEY_QUALITY_GITHUB_TOKEN;

impl QualityService {
    /// Persist a fetched TRaSH/Profilarr sync bundle transactionally, invalidating the compiled
    /// ruleset cache and scheduling cutoff recomputation jobs for updated profiles.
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
            .write_tx_retry(|tx| {
                let cf_delta = plan.cf_delta.clone();
                let profile_delta = plan.profile_delta.clone();
                let mut tx_warnings = base_warnings.clone();
                let sync_policy = sync_policy.clone();
                let etag = etag.clone();
                Box::pin(async move {
                    let mut advisory_keys = vec!["quality:sync".to_string()];
                    if let Some(src_id) = source_id {
                        advisory_keys.push(format!("profile_sync_source:{}", src_id.as_i64()));
                    }
                    let advisory_refs: Vec<&str> =
                        advisory_keys.iter().map(String::as_str).collect();
                    acquire_tx_advisory_locks(tx, &advisory_refs).await?;
                    // Refresh live CF IDs inside `write_tx` so concurrent CF deletions between
                    // `ReadDb` prefilter and `write_tx` can never trigger FK violations.
                    let mut ext_id_to_cf_id = refresh_ext_id_to_cf_id_in_tx(tx).await?;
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
            match self.enqueue_profile_cutoff_recompute(*pid).await {
                Ok(Some(jid)) => recompute_job_ids.push(jid),
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(profile_id = %pid, error = %err, "Failed enqueuing profile cutoff recompute after sync");
                }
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
        let clean_err = redact_urls_in_text(err);
        let _ = self
            .db
            .write_tx_retry(|tx| {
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

    pub(super) fn require_http(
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

    pub(super) async fn build_quality_sync_client(&self) -> Result<QualitySyncClient, CoreError> {
        let (http_factory, http_resilience) = self.require_http()?;
        let github_token = self.get_quality_github_token().await.ok().flatten();
        Ok(QualitySyncClient::new(http_factory.clone())
            .with_resilience(http_resilience.clone())
            .with_github_token(github_token))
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
    use crate::quality::SaveProfileSyncSourceInput;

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
                language: Some("original".to_string()),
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
        assert_eq!(prof_after_first.language, "original");

        tokio::time::sleep(std::time::Duration::from_millis(15)).await;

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
        use secrecy::{ExposeSecret, SecretString};
        use crate::config_store::ConfigStore;
        use crate::crypto::SecretKey;

        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
        let store = ConfigStore::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));
        let quality = QualityService::new(db).with_config_store(store);

        assert!(!quality.has_quality_github_token().await.unwrap());
        assert!(
            quality
                .set_quality_github_token(Some(&SecretString::from("ghp_secret_123".to_string())))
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
