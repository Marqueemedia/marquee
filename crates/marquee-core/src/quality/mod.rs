//! Quality ruleset service (`QualityService`), compiled ruleset cache, and cutoff recompute jobs.
//!
//! Owns `QualityService`, instance-owned epoch-guarded `CompiledRuleset` caching, `RollupPolicy`
//! resolution, and `RecomputeProfileCutoffsHandler`. Does *not* own pure scoring logic
//! (`marquee_domain::quality`) or external TRaSH/Profilarr HTTP clients (`marquee_integrations`).
//! Invariants: ruleset loads run on `ReadDb`; profile/CF/release-profile writes invalidate the
//! cache and enqueue cutoff recomputation asynchronously.

mod custom_formats;
mod definitions;
mod delay_profiles;
mod profiles;
mod release_profiles;
mod scoring;
mod simple_clone;
mod sync;
mod types;
mod validation;

pub use sync::CONFIG_KEY_QUALITY_GITHUB_TOKEN;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use marquee_db::DbPools;
use marquee_db::entities::{custom_formats as cf_entity, release_profile_tags, release_profiles as rp_entity};
use marquee_db::rollups::{DEFAULT_SEADEX_MIN_BONUS_DELTA, RollupPolicy};
use marquee_domain::quality::{CompiledRuleset, CustomFormat, ReleaseProfileRule};
use marquee_domain::{JobId, QualityProfileId, QueueClass, TagId};
use marquee_integrations::http::HttpClientFactory;
use marquee_integrations::resilience::HttpResilience;
use sea_orm::{ConnectionTrait, EntityTrait, QueryOrder, TransactionTrait};
use serde_json::{Value, json};

use crate::config_store::ConfigStore;
use crate::error::CoreError;
use crate::jobs::{EnqueueJobRequest, JobContext, JobEngine, JobHandler};

use self::custom_formats::model_to_domain_custom_format;
use self::release_profiles::model_to_domain_release_profile;

pub use self::profiles::profile_view_to_domain;
pub use self::sync::ProfileSyncJobHandler;
pub use self::types::{
    CatalogImportSummary, CatalogProfileEntryView, CustomFormatView, DelayProfileView,
    PreferredProtocol, ProfileSyncSourceView, QualityDefinitionView, QualityProfileView,
    ReleaseProfileView, SaveCustomFormatInput, SaveDelayProfileInput, SaveProfileSyncSourceInput,
    SaveQualityProfileInput, SaveReleaseProfileInput, SyncApplySummary,
    UpdateQualityDefinitionInput,
};

pub const JOB_RECOMPUTE_PROFILE_CUTOFFS: &str = "recompute_profile_cutoffs";
pub const JOB_PROFILE_SYNC: &str = "profile_sync";
pub(super) const CONFIG_KEY_BAD_GROUPS_FEED: &str = "quality.bad_groups_feed";
pub(super) const BAD_GROUPS_SCHEMA_VERSION: i32 = 1;
pub(super) const MAX_DELAY_MINS: i32 = 525_600; // 1 year cap for safety

type RulesetCacheSlot = Arc<RwLock<Option<(u64, Arc<CompiledRuleset>)>>>;

#[derive(Clone)]
pub struct QualityService {
    pub(super) db: DbPools,
    pub(super) jobs: Option<JobEngine>,
    pub(super) config_store: Option<ConfigStore>,
    pub(super) http_factory: Option<HttpClientFactory>,
    pub(super) http_resilience: Option<HttpResilience>,
    ruleset_cache: RulesetCacheSlot,
    ruleset_epoch: Arc<AtomicU64>,
}

impl QualityService {
    pub fn new(db: DbPools) -> Self {
        Self {
            db,
            jobs: None,
            config_store: None,
            http_factory: None,
            http_resilience: None,
            ruleset_cache: Arc::new(RwLock::new(None)),
            ruleset_epoch: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn with_jobs(mut self, jobs: JobEngine) -> Self {
        self.jobs = Some(jobs);
        self
    }

    pub fn with_config_store(mut self, config_store: ConfigStore) -> Self {
        self.config_store = Some(config_store);
        self
    }

    pub fn with_http(
        mut self,
        http_factory: HttpClientFactory,
        http_resilience: HttpResilience,
    ) -> Self {
        self.http_factory = Some(http_factory);
        self.http_resilience = Some(http_resilience);
        self
    }

    /// Resolve the active [`RollupPolicy`] (community bad release groups + SeaDex bonus floor)
    /// honoring `AutomationSettings.{bad_groups_enabled, seadex_enabled, seadex_preferred_bonus, seadex_best_bonus}`.
    pub async fn resolve_rollup_policy(&self) -> Result<RollupPolicy, CoreError> {
        let bad_groups = self.active_bad_groups().await;
        let mut seadex_min_bonus_delta = DEFAULT_SEADEX_MIN_BONUS_DELTA;
        if let Some(ref store) = self.config_store
            && let Ok(Some((_, auto))) = store
                .get_json::<crate::settings::AutomationSettings>(
                    crate::settings::CONFIG_KEY_AUTOMATION,
                )
                .await
        {
            seadex_min_bonus_delta = if auto.seadex_enabled {
                auto.seadex_preferred_bonus
                    .min(auto.seadex_best_bonus)
                    .max(1)
            } else {
                0
            };
        }
        Ok(RollupPolicy {
            bad_groups,
            seadex_min_bonus_delta,
        })
    }

    pub fn invalidate_ruleset(&self) {
        self.ruleset_epoch.fetch_add(1, Ordering::AcqRel);
        let mut guard = self
            .ruleset_cache
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *guard = None;
    }

    pub async fn compiled_ruleset(&self) -> Result<Arc<CompiledRuleset>, CoreError> {
        {
            let guard = self.ruleset_cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some((_, cached)) = guard.as_ref() {
                return Ok(Arc::clone(cached));
            }
        }

        let epoch = self.ruleset_epoch.load(Ordering::Acquire);
        let rtx = self.db.read().conn().begin().await?;
        let (domain_cfs, domain_rps) = load_ruleset_domain_models_from_db(&rtx).await?;
        rtx.commit().await?;

        // Offload regex compilation to `spawn_blocking` after committing the read snapshot so
        // async worker threads and SQLite read connections are never held across large compiles.
        let compiled = if domain_cfs.len() + domain_rps.len() >= 16 {
            tokio::task::spawn_blocking(move || {
                Arc::new(CompiledRuleset::compile(&domain_cfs, &domain_rps))
            })
            .await
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Ruleset compile panicked: {e}")))?
        } else {
            Arc::new(CompiledRuleset::compile(&domain_cfs, &domain_rps))
        };

        if self.ruleset_epoch.load(Ordering::Acquire) == epoch {
            let mut guard = self
                .ruleset_cache
                .write()
                .unwrap_or_else(|e| e.into_inner());
            if self.ruleset_epoch.load(Ordering::Acquire) == epoch {
                *guard = Some((epoch, Arc::clone(&compiled)));
            }
        }
        Ok(compiled)
    }

    pub(super) async fn enqueue_profile_cutoff_recompute(
        &self,
        profile_id: QualityProfileId,
    ) -> Result<Option<JobId>, CoreError> {
        let Some(ref jobs) = self.jobs else {
            return Ok(None);
        };
        let res = jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_RECOMPUTE_PROFILE_CUTOFFS.to_string(),
                queue_class: QueueClass::Fast,
                dedup_key: Some(format!("recompute_profile_cutoffs:{}", profile_id.as_i64())),
                priority: 0,
                payload: json!({ "quality_profile_id": profile_id.as_i64() }),
                max_attempts: 1,
                created_by_user_id: None,
            })
            .await?;
        Ok(Some(res.job_id))
    }

    pub(super) async fn enqueue_detached_targets_recompute(
        &self,
        deleted_profile_id: QualityProfileId,
        target_ids: Vec<i64>,
    ) -> Result<Option<JobId>, CoreError> {
        let Some(ref jobs) = self.jobs else {
            return Ok(None);
        };
        let res = jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_RECOMPUTE_PROFILE_CUTOFFS.to_string(),
                queue_class: QueueClass::Fast,
                dedup_key: Some(format!(
                    "recompute_detached_targets:{}",
                    deleted_profile_id.as_i64()
                )),
                priority: 0,
                payload: json!({ "detached_target_ids": target_ids }),
                max_attempts: 1,
                created_by_user_id: None,
            })
            .await?;
        Ok(Some(res.job_id))
    }
}

/// Registered `JobHandler` for `JOB_RECOMPUTE_PROFILE_CUTOFFS`.
pub struct RecomputeProfileCutoffsHandler;

#[async_trait]
impl JobHandler for RecomputeProfileCutoffsHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        if let Some(arr) = ctx
            .payload
            .get("detached_target_ids")
            .and_then(Value::as_array)
        {
            let target_ids: Vec<i64> = arr.iter().filter_map(Value::as_i64).collect();
            let recomputed = ctx
                .runtime
                .targets
                .recompute_cutoffs_for_detached_targets(&target_ids)
                .await?;
            return Ok(Some(json!({
                "detached_targets_recomputed": recomputed,
            })));
        }
        let profile_id = ctx
            .payload
            .get("quality_profile_id")
            .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse::<i64>().ok()))
            .ok_or_else(|| anyhow::anyhow!("Missing quality_profile_id in job payload"))?;
        let recomputed = ctx
            .runtime
            .targets
            .recompute_cutoffs_for_profile(QualityProfileId::new(profile_id))
            .await?;
        Ok(Some(json!({
            "quality_profile_id": profile_id,
            "targets_recomputed": recomputed,
        })))
    }
}

pub(crate) async fn load_ruleset_domain_models_from_db<C: ConnectionTrait>(
    conn: &C,
) -> Result<(Vec<CustomFormat>, Vec<ReleaseProfileRule>), sea_orm::DbErr> {
    let cfs = cf_entity::Entity::find()
        .order_by_asc(cf_entity::Column::Id)
        .all(conn)
        .await?;
    let rps = rp_entity::Entity::find()
        .order_by_asc(rp_entity::Column::Id)
        .all(conn)
        .await?;
    let rp_tags = release_profile_tags::Entity::find().all(conn).await?;

    let mut rp_tag_map: HashMap<i64, Vec<TagId>> = HashMap::new();
    for join in rp_tags {
        rp_tag_map
            .entry(join.release_profile_id)
            .or_default()
            .push(TagId::new(join.tag_id));
    }

    let domain_cfs: Vec<CustomFormat> = cfs
        .into_iter()
        .map(model_to_domain_custom_format)
        .collect();
    let domain_rps: Vec<ReleaseProfileRule> = rps
        .into_iter()
        .map(|m| {
            let tag_ids = rp_tag_map.remove(&m.id).unwrap_or_default();
            model_to_domain_release_profile(m, tag_ids)
        })
        .collect();

    Ok((domain_cfs, domain_rps))
}

pub(crate) async fn load_compiled_ruleset_from_db<C: ConnectionTrait>(
    conn: &C,
) -> Result<CompiledRuleset, sea_orm::DbErr> {
    let (domain_cfs, domain_rps) = load_ruleset_domain_models_from_db(conn).await?;
    Ok(CompiledRuleset::compile(&domain_cfs, &domain_rps))
}
