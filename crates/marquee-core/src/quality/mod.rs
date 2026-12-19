mod custom_formats;
mod definitions;
mod delay_profiles;
mod profiles;
mod release_profiles;
mod scoring;
mod sync;
mod types;
mod validation;

pub use sync::CONFIG_KEY_QUALITY_GITHUB_TOKEN;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use marquee_db::DbPools;
use marquee_db::entities::{custom_formats as cf_entity, release_profile_tags, release_profiles as rp_entity};
use marquee_domain::quality::{CompiledRuleset, CustomFormat, ReleaseProfileRule};
use marquee_domain::{JobId, QualityProfileId, QueueClass, TagId};
use sea_orm::{ConnectionTrait, EntityTrait, QueryOrder, TransactionTrait};
use serde_json::json;

use crate::config_store::ConfigStore;
use crate::error::CoreError;
use crate::jobs::{EnqueueJobRequest, JobEngine};

use self::custom_formats::model_to_domain_custom_format;
use self::release_profiles::model_to_domain_release_profile;

pub use self::profiles::profile_view_to_domain;
pub use self::sync::ProfileSyncJobHandler;
pub use self::types::{
    CustomFormatView, DelayProfileView, PreferredProtocol, ProfileSyncSourceView,
    QualityDefinitionView, QualityProfileView, ReleaseProfileView, SaveCustomFormatInput,
    SaveDelayProfileInput, SaveProfileSyncSourceInput, SaveQualityProfileInput,
    SaveReleaseProfileInput, SyncApplySummary, UpdateQualityDefinitionInput,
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
    ruleset_cache: RulesetCacheSlot,
    ruleset_epoch: Arc<AtomicU64>,
}

impl QualityService {
    pub fn new(db: DbPools) -> Self {
        Self {
            db,
            jobs: None,
            config_store: None,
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
        let compiled = Arc::new(load_compiled_ruleset_from_db(&rtx).await?);
        rtx.commit().await?;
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
}

pub(crate) async fn load_compiled_ruleset_from_db<C: ConnectionTrait>(
    conn: &C,
) -> Result<CompiledRuleset, sea_orm::DbErr> {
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

    Ok(CompiledRuleset::compile(&domain_cfs, &domain_rps))
}
