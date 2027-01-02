//! Leaving Soon grace workflow, auto-rescue, `DowngradeToSibling`, and retention execution jobs.
//!
//! Owns [`LeavingSoonItemView`], [`RetentionEvalRunSummary`], [`RetentionExecRunSummary`],
//! [`RetentionTargetLifecycleHook`], [`RetentionEvaluateJobHandler`],
//! [`RetentionExecuteJobHandler`], and execution methods on [`RetentionService`].
//! Does *not* own rule CRUD (`retention::rules`), safety-gate dry-run evaluation
//! (`retention::preview`), or watch-activity polling (`retention::watch_sync`).
//! Invariants: `list_leaving_soon` is strictly `ReadDb`; disk/recycle-bin deletions delegate to
//! `TargetService` outside DB write transactions and honor `read_only_mode`; `DowngradeToSibling`
//! never retires the high-tier target until a sibling target has `file_count > 0`.

use std::collections::{BTreeSet, HashMap, HashSet};

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use marquee_db::entities::{
    episodes, media_external_ids, media_file_episodes, media_files, media_items,
    media_watch_state, media_watch_sync_cursors, retention_candidates, retention_history,
    retention_rules, root_folders, tracked_downloads, version_target_tags, version_targets,
};
use marquee_domain::{
    EpisodeId, LibraryId, MediaFileId, MediaItemId, MinimumAvailability, MonitorNewItems,
    MonitorPreset, QualityProfileId, QueueClass, RetentionActionKind, RetentionCandidateState,
    RetentionSafetyLimits, RootFolderId, SourceKind, VersionTargetId,
};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::media_servers::media_server_capabilities;
use sea_orm::sea_query::OnConflict;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, Set,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::auth::AuthPrincipal;
use crate::error::{CoreError, is_unique_violation};
use crate::events::DomainEvent;
use crate::hooks::TargetLifecycleHook;
use crate::iam::IamService;
use crate::jobs::{EnqueueJobRequest, JobContext, JobHandler, target_search_dedup_key};
use crate::media_fs::load_media_management_config;
use crate::targets::CreateVersionTargetInput;

use super::RetentionService;
use super::rules::model_to_view;

pub const JOB_RETENTION_EVALUATE: &str = "retention_evaluate";
pub const JOB_RETENTION_EXECUTE: &str = "retention_execute";
pub const KEEP_TAG_NAME: &str = "keep";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeavingSoonItemView {
    pub id: i64,
    pub rule_id: i64,
    pub rule_name: String,
    pub media_item_id: MediaItemId,
    pub version_target_id: VersionTargetId,
    pub title: String,
    pub media_type: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub action_kind: String,
    pub state: String,
    pub reclaimable_bytes: i64,
    pub hardlinked_seeding: bool,
    pub reasons: Vec<String>,
    pub staged_at: DateTime<Utc>,
    pub scheduled_action_at: DateTime<Utc>,
    pub days_remaining: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RetentionEvalRunSummary {
    pub rescued_count: usize,
    pub rules_evaluated: usize,
    pub rules_halted: usize,
    pub candidates_staged: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RetentionExecRunSummary {
    pub rescued_count: usize,
    pub pruned_count: usize,
    pub downgraded_count: usize,
    pub awaiting_downgrade_count: usize,
    pub rolling_pruned_count: usize,
    pub freed_bytes: u64,
    pub skipped_read_only: bool,
    pub errors_count: usize,
}

/// Resolves a media file path on disk, handling standalone movie targets where `folder_path`
/// already points directly at the regular video file (avoiding `ENOTDIR` on `Movie.mkv/Movie.mkv`).
pub(super) fn resolve_retention_file_path(
    root_dir: &std::path::Path,
    folder_path: &str,
    rel_path: &str,
) -> std::path::PathBuf {
    let target_dir = root_dir.join(folder_path);
    if std::fs::symlink_metadata(&target_dir).is_ok_and(|m| m.is_file()) {
        target_dir
    } else {
        target_dir.join(rel_path)
    }
}

/// Verifies whether `sibling` fully covers `source` before `DowngradeToSibling` retires `source`.
/// For Movies, any `sibling.file_count > 0` suffices; for Series/Anime, the sibling must have
/// `missing_monitored_count == 0` and cover every episode currently linked to files on `source`.
async fn sibling_covers_source_target_conn<C: sea_orm::ConnectionTrait>(
    conn: &C,
    source_target_id: i64,
    media_type: &str,
    sibling: &version_targets::Model,
) -> Result<bool, CoreError> {
    if sibling.file_count <= 0 {
        return Ok(false);
    }
    if !matches!(media_type, "series" | "anime") {
        return Ok(true);
    }
    if sibling.missing_monitored_count > 0 {
        return Ok(false);
    }
    let src_file_ids: Vec<i64> = media_files::Entity::find()
        .filter(media_files::Column::VersionTargetId.eq(source_target_id))
        .all(conn)
        .await?
        .into_iter()
        .map(|f| f.id)
        .collect();
    if src_file_ids.is_empty() {
        return Ok(true);
    }
    let mut src_ep_ids: HashSet<i64> = HashSet::new();
    for chunk in src_file_ids.chunks(400) {
        for j in media_file_episodes::Entity::find()
            .filter(media_file_episodes::Column::MediaFileId.is_in(chunk.to_vec()))
            .all(conn)
            .await?
        {
            src_ep_ids.insert(j.episode_id);
        }
    }
    if src_ep_ids.is_empty() {
        return Ok(sibling.available_episode_count > 0);
    }
    let sib_file_ids: Vec<i64> = media_files::Entity::find()
        .filter(media_files::Column::VersionTargetId.eq(sibling.id))
        .all(conn)
        .await?
        .into_iter()
        .map(|f| f.id)
        .collect();
    if sib_file_ids.is_empty() {
        return Ok(false);
    }
    let mut sib_ep_ids: HashSet<i64> = HashSet::new();
    for chunk in sib_file_ids.chunks(400) {
        for j in media_file_episodes::Entity::find()
            .filter(media_file_episodes::Column::MediaFileId.is_in(chunk.to_vec()))
            .all(conn)
            .await?
        {
            sib_ep_ids.insert(j.episode_id);
        }
    }
    Ok(src_ep_ids.is_subset(&sib_ep_ids))
}

/// Core-to-retention hook promoting `awaiting_downgrade_import` candidates back to
/// `leaving_soon` (due immediately) once their sibling target fully covers the source target.
pub struct RetentionTargetLifecycleHook;

#[async_trait]
impl TargetLifecycleHook for RetentionTargetLifecycleHook {
    async fn on_target_changed_tx(
        &self,
        tx: &DatabaseTransaction,
        version_target_id: VersionTargetId,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        let Some(target) = version_targets::Entity::find_by_id(version_target_id.as_i64())
            .one(tx)
            .await?
        else {
            return Ok(Vec::new());
        };
        if target.file_count <= 0 {
            return Ok(Vec::new());
        }
        let awaiting = retention_candidates::Entity::find()
            .filter(
                retention_candidates::Column::State
                    .eq(RetentionCandidateState::AwaitingDowngradeImport.as_str()),
            )
            .filter(
                retention_candidates::Column::ReplacementTargetId
                    .eq(version_target_id.as_i64()),
            )
            .all(tx)
            .await?;
        if awaiting.is_empty() {
            return Ok(Vec::new());
        }
        let media_type = media_items::Entity::find_by_id(target.media_item_id)
            .one(tx)
            .await?
            .map(|m| m.media_type)
            .unwrap_or_default();
        let now = Utc::now().fixed_offset();
        for cand in awaiting {
            if !sibling_covers_source_target_conn(
                tx,
                cand.version_target_id,
                &media_type,
                &target,
            )
            .await?
            {
                continue;
            }
            let mut am: retention_candidates::ActiveModel = cand.into();
            am.state = Set(RetentionCandidateState::LeavingSoon.as_str().to_string());
            am.scheduled_action_at = Set(now);
            am.update(tx).await?;
        }
        Ok(Vec::new())
    }
}

fn parse_reasons(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(raw).unwrap_or_default()
}

impl RetentionService {
    /// Lists all active Leaving Soon & awaiting-downgrade candidates. Strictly `ReadDb`.
    pub async fn list_leaving_soon(&self) -> Result<Vec<LeavingSoonItemView>, CoreError> {
        let conn = self.db.read().conn();
        let candidates = retention_candidates::Entity::find()
            .order_by_asc(retention_candidates::Column::ScheduledActionAt)
            .order_by_asc(retention_candidates::Column::Id)
            .all(conn)
            .await?;
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let rule_ids: Vec<i64> = candidates
            .iter()
            .map(|c| c.rule_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let media_ids: Vec<i64> = candidates
            .iter()
            .map(|c| c.media_item_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let rules_map: HashMap<i64, retention_rules::Model> = retention_rules::Entity::find()
            .filter(retention_rules::Column::Id.is_in(rule_ids))
            .all(conn)
            .await?
            .into_iter()
            .map(|r| (r.id, r))
            .collect();

        let mut items_map: HashMap<i64, media_items::Model> = HashMap::new();
        for chunk in media_ids.chunks(400) {
            for item in media_items::Entity::find()
                .filter(media_items::Column::Id.is_in(chunk.to_vec()))
                .all(conn)
                .await?
            {
                items_map.insert(item.id, item);
            }
        }

        let now = Utc::now();
        let mut out = Vec::with_capacity(candidates.len());
        for c in candidates {
            let Some(rule) = rules_map.get(&c.rule_id) else {
                continue;
            };
            let Some(item) = items_map.get(&c.media_item_id) else {
                continue;
            };
            let scheduled = c.scheduled_action_at.to_utc();
            let days_remaining = ((scheduled - now).num_seconds().max(0) + 86_399) / 86_400;
            out.push(LeavingSoonItemView {
                id: c.id,
                rule_id: c.rule_id,
                rule_name: rule.name.clone(),
                media_item_id: MediaItemId::new(c.media_item_id),
                version_target_id: VersionTargetId::new(c.version_target_id),
                title: item.title.clone(),
                media_type: item.media_type.clone(),
                year: item.year,
                poster_url: item.poster_url.clone(),
                action_kind: rule.action_kind.clone(),
                state: c.state,
                reclaimable_bytes: c.reclaimable_bytes,
                hardlinked_seeding: c.hardlinked_seeding,
                reasons: parse_reasons(&c.matched_reason_json),
                staged_at: c.staged_at.to_utc(),
                scheduled_action_at: scheduled,
                days_remaining,
            });
        }
        Ok(out)
    }

    pub(super) async fn find_keep_tag_id(&self) -> Result<Option<i64>, CoreError> {
        let Some(ref tags) = self.tags else {
            return Ok(None);
        };
        Ok(tags
            .list()
            .await?
            .into_iter()
            .find(|t| t.name.eq_ignore_ascii_case(KEEP_TAG_NAME))
            .map(|t| t.id.as_i64()))
    }

    async fn ensure_keep_tag_id(&self) -> Result<i64, CoreError> {
        let Some(ref tags) = self.tags else {
            return Err(CoreError::Internal(anyhow::anyhow!(
                "TagService not wired on RetentionService"
            )));
        };
        if let Some(id) = self.find_keep_tag_id().await? {
            return Ok(id);
        }
        match tags.create(KEEP_TAG_NAME).await {
            Ok(created) => Ok(created.id.as_i64()),
            Err(CoreError::Conflict(_)) => self
                .find_keep_tag_id()
                .await?
                .ok_or_else(|| CoreError::Internal(anyhow::anyhow!("Failed to locate keep tag"))),
            Err(e) => Err(e),
        }
    }

    /// Applies the `"keep"` exclusion tag to the candidate's target and removes all pending
    /// `retention_candidates` rows for that target atomically after verifying live RBAC.
    pub async fn keep_permanently(
        &self,
        actor: &AuthPrincipal,
        candidate_id: i64,
    ) -> Result<(), CoreError> {
        let keep_tag_id = self.ensure_keep_tag_id().await?;

        self.db
            .write_tx_retry(|tx| {
                let actor = actor.clone();
                Box::pin(async move {
                    let live = IamService::resolve_live_principal_tx(tx, &actor).await?;
                    if !live.has_permission("library.manage")
                        && !live.has_permission("requests.manage")
                    {
                        return Err(CoreError::Forbidden(
                            "Keeping a Leaving Soon item requires library.manage or requests.manage"
                                .into(),
                        ));
                    }
                    let cand = retention_candidates::Entity::find_by_id(candidate_id)
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!(
                                "Retention candidate {candidate_id} not found"
                            ))
                        })?;
                    let target_id = cand.version_target_id;
                    if version_targets::Entity::find_by_id(target_id)
                        .one(tx)
                        .await?
                        .is_none()
                    {
                        retention_candidates::Entity::delete_by_id(candidate_id)
                            .exec(tx)
                            .await?;
                        return Err(CoreError::NotFound(format!(
                            "Target {target_id} no longer exists"
                        )));
                    }
                    version_target_tags::Entity::insert(version_target_tags::ActiveModel {
                        version_target_id: Set(target_id),
                        tag_id: Set(keep_tag_id),
                    })
                    .on_conflict(
                        OnConflict::columns([
                            version_target_tags::Column::VersionTargetId,
                            version_target_tags::Column::TagId,
                        ])
                        .do_nothing()
                        .to_owned(),
                    )
                    .exec(tx)
                    .await?;
                    retention_candidates::Entity::delete_many()
                        .filter(retention_candidates::Column::VersionTargetId.eq(target_id))
                        .exec(tx)
                        .await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await
    }

    async fn rescued_candidate_ids(
        &self,
        candidates: &[retention_candidates::Model],
        rules_by_id: &HashMap<i64, retention_rules::Model>,
    ) -> Result<HashSet<i64>, CoreError> {
        if candidates.is_empty() {
            return Ok(HashSet::new());
        }
        let conn = self.db.read().conn();
        let media_ids: Vec<i64> = candidates
            .iter()
            .map(|c| c.media_item_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let target_ids: Vec<i64> = candidates
            .iter()
            .map(|c| c.version_target_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let keep_tag_id = self.find_keep_tag_id().await?;
        let mut tags_by_target: HashMap<i64, HashSet<i64>> = HashMap::new();
        for chunk in target_ids.chunks(400) {
            for link in version_target_tags::Entity::find()
                .filter(version_target_tags::Column::VersionTargetId.is_in(chunk.to_vec()))
                .all(conn)
                .await?
            {
                tags_by_target
                    .entry(link.version_target_id)
                    .or_default()
                    .insert(link.tag_id);
            }
        }

        let mut latest_watch: HashMap<i64, DateTime<Utc>> = HashMap::new();
        for chunk in media_ids.chunks(400) {
            for ws in media_watch_state::Entity::find()
                .filter(media_watch_state::Column::MediaItemId.is_in(chunk.to_vec()))
                .all(conn)
                .await?
            {
                if let Some(lw) = ws.last_watched_at {
                    let utc = lw.to_utc();
                    latest_watch
                        .entry(ws.media_item_id)
                        .and_modify(|prev| {
                            if utc > *prev {
                                *prev = utc;
                            }
                        })
                        .or_insert(utc);
                }
            }
        }

        let typed_mids: Vec<MediaItemId> = media_ids.into_iter().map(MediaItemId::new).collect();
        let watchlisted = match self.watchlist_lookup {
            Some(ref wl) => wl.watchlisted_media_item_ids(&typed_mids).await?,
            None => HashSet::new(),
        };

        let mut rescued = HashSet::new();
        for c in candidates {
            let staged_at = c.staged_at.to_utc();
            // Rescue 1: Played after staging.
            if latest_watch
                .get(&c.media_item_id)
                .is_some_and(|lw| *lw > staged_at)
            {
                rescued.insert(c.id);
                continue;
            }
            // Rescue 2: Added to any watchlist (when rule excludes watchlisted items).
            let exclude_wl = rules_by_id
                .get(&c.rule_id)
                .map(|r| model_to_view(r.clone()).rule.conditions.exclude_on_watchlist)
                .unwrap_or(true);
            if exclude_wl && watchlisted.contains(&MediaItemId::new(c.media_item_id)) {
                rescued.insert(c.id);
                continue;
            }
            // Rescue 3: Tagged "keep" or matches a rule exclude_tag_id.
            if let Some(tag_set) = tags_by_target.get(&c.version_target_id) {
                if keep_tag_id.is_some_and(|kid| tag_set.contains(&kid)) {
                    rescued.insert(c.id);
                    continue;
                }
                if let Some(rule_model) = rules_by_id.get(&c.rule_id) {
                    let view = model_to_view(rule_model.clone());
                    if view
                        .rule
                        .scope
                        .exclude_tag_ids
                        .iter()
                        .any(|tid| tag_set.contains(&tid.as_i64()))
                    {
                        rescued.insert(c.id);
                    }
                }
            }
        }
        Ok(rescued)
    }

    /// Runs auto-rescue across existing candidates, then evaluates all enabled non-`dry_run`
    /// rules and stages matched targets into `retention_candidates` (`leaving_soon`).
    pub async fn evaluate_all_rules(
        &self,
        cancel: &CancellationToken,
    ) -> Result<RetentionEvalRunSummary, CoreError> {
        let mut summary = RetentionEvalRunSummary::default();
        let conn = self.db.read().conn();

        let all_rules = retention_rules::Entity::find()
            .order_by_asc(retention_rules::Column::Priority)
            .order_by_asc(retention_rules::Column::Id)
            .all(conn)
            .await?;
        let rules_by_id: HashMap<i64, retention_rules::Model> =
            all_rules.iter().map(|r| (r.id, r.clone())).collect();

        // Step A: Auto-rescue existing candidates.
        let existing_cands = retention_candidates::Entity::find().all(conn).await?;
        let rescued_ids = self
            .rescued_candidate_ids(&existing_cands, &rules_by_id)
            .await?;
        if !rescued_ids.is_empty() {
            let ids_vec: Vec<i64> = rescued_ids.into_iter().collect();
            summary.rescued_count = ids_vec.len();
            self.db
                .write_tx_retry(|tx| {
                    let ids_vec = ids_vec.clone();
                    Box::pin(async move {
                        retention_candidates::Entity::delete_many()
                            .filter(retention_candidates::Column::Id.is_in(ids_vec))
                            .exec(tx)
                            .await?;
                        Ok::<_, CoreError>(())
                    })
                })
                .await?;
        }

        // Step B: Stage new matches for enabled, non-dry-run rules.
        let now = Utc::now();
        let now_fixed = now.fixed_offset();
        for rule in all_rules {
            if cancel.is_cancelled() {
                break;
            }
            if !rule.enabled || rule.dry_run {
                continue;
            }
            summary.rules_evaluated += 1;
            let report = self.preview_rule(rule.id).await?;
            if let Some(reason) = report.halted_reason {
                summary.rules_halted += 1;
                tracing::warn!(
                    rule_id = rule.id,
                    rule_name = %rule.name,
                    reason = %reason,
                    "retention rule evaluation halted by safety gate"
                );
                continue;
            }
            let scheduled_at = (now + Duration::days(i64::from(rule.grace_days.max(0))))
                .fixed_offset();
            let cand_mids: Vec<marquee_domain::MediaItemId> =
                report.candidates.iter().map(|c| c.media_item_id).collect();
            let cand_tids: Vec<marquee_domain::VersionTargetId> =
                report.candidates.iter().map(|c| c.version_target_id).collect();
            let watchlisters_by_mid = match self.watchlist_lookup {
                Some(ref wl) if !cand_mids.is_empty() => wl
                    .watchlisted_users_by_media_item_ids(&cand_mids)
                    .await
                    .unwrap_or_default(),
                _ => HashMap::new(),
            };
            let req_prov_by_tid = match self.request_provenance {
                Some(ref rp) if !cand_tids.is_empty() => rp
                    .request_provenance_for_targets(&cand_tids)
                    .await
                    .unwrap_or_default(),
                _ => HashMap::new(),
            };
            let mut audiences_by_tid: HashMap<i64, Vec<marquee_domain::UserId>> = HashMap::new();
            for cand in &report.candidates {
                let mut users: HashSet<marquee_domain::UserId> = HashSet::new();
                if let Some(wl_uids) = watchlisters_by_mid.get(&cand.media_item_id) {
                    users.extend(wl_uids.iter().copied());
                }
                if let Some(prov) = req_prov_by_tid.get(&cand.version_target_id) {
                    users.extend(prov.requester_user_ids.iter().copied());
                }
                if !users.is_empty() {
                    let mut v: Vec<marquee_domain::UserId> = users.into_iter().collect();
                    v.sort_unstable();
                    audiences_by_tid.insert(cand.version_target_id.as_i64(), v);
                }
            }
            let grace_days = rule.grace_days.max(0);
            let staged_this_rule = self
                .db
                .write_tx_retry(|tx| {
                    let candidates = report.candidates.clone();
                    let audiences_by_tid = audiences_by_tid.clone();
                    let rule_id = rule.id;
                    Box::pin(async move {
                        let existing_target_ids: HashSet<i64> =
                            retention_candidates::Entity::find()
                                .all(tx)
                                .await?
                                .into_iter()
                                .map(|c| c.version_target_id)
                                .collect();
                        let mut added = 0usize;
                        for cand in candidates {
                            let tid = cand.version_target_id.as_i64();
                            if existing_target_ids.contains(&tid) {
                                continue;
                            }
                            let reasons_json = serde_json::to_string(&cand.reasons)
                                .unwrap_or_else(|_| "[]".to_string());
                            let res = retention_candidates::ActiveModel {
                                rule_id: Set(rule_id),
                                media_item_id: Set(cand.media_item_id.as_i64()),
                                version_target_id: Set(tid),
                                state: Set(RetentionCandidateState::LeavingSoon
                                    .as_str()
                                    .to_string()),
                                matched_reason_json: Set(reasons_json),
                                reclaimable_bytes: Set(cand.reclaimable_bytes.min(i64::MAX as u64) as i64),
                                hardlinked_seeding: Set(cand.hardlinked_seeding),
                                staged_at: Set(now_fixed),
                                scheduled_action_at: Set(scheduled_at),
                                ..Default::default()
                            }
                            .insert(tx)
                            .await;
                            match res {
                                Ok(_) => {
                                    added += 1;
                                    if let Some(audience) = audiences_by_tid.get(&tid)
                                        && !audience.is_empty()
                                    {
                                        let _ = crate::mobile_push::enqueue_mobile_notification_for_users_tx(
                                            tx,
                                            audience,
                                            Some("library.view"),
                                            &crate::mobile_push::MobileNotificationInput {
                                                category: "leaving_soon".to_string(),
                                                title: format!("Leaving Soon: {}", cand.title),
                                                body: format!(
                                                    "'{}' is scheduled for removal in {grace_days} day(s).",
                                                    cand.title
                                                ),
                                                deep_link: Some("marquee://leaving-soon".to_string()),
                                                metadata: crate::mobile_push::MobileNotificationMetadata {
                                                    media_item_id: Some(cand.media_item_id.as_i64()),
                                                    version_target_id: Some(tid),
                                                    actions: vec!["keep_watchlist".to_string()],
                                                    ..Default::default()
                                                },
                                            },
                                        )
                                        .await?;
                                    }
                                }
                                Err(e) if is_unique_violation(&e) => {}
                                Err(e) => return Err(CoreError::from(e)),
                            }
                        }
                        Ok::<_, CoreError>(added)
                    })
                })
                .await?;
            summary.candidates_staged += staged_this_rule;
        }
        Ok(summary)
    }

    /// Executes due `leaving_soon` and ready `awaiting_downgrade_import` candidates after
    /// re-checking `read_only_mode`, rule enablement, auto-rescue, and Safety Gates 1–4.
    pub async fn execute_due_candidates(
        &self,
        cancel: &CancellationToken,
    ) -> Result<RetentionExecRunSummary, CoreError> {
        let mut summary = RetentionExecRunSummary::default();
        let mm_cfg = load_media_management_config(&self.config_store).await?;
        if mm_cfg.read_only_mode {
            summary.skipped_read_only = true;
            return Ok(summary);
        }
        let Some(ref targets_svc) = self.targets else {
            return Err(CoreError::Internal(anyhow::anyhow!(
                "TargetService not wired on RetentionService"
            )));
        };

        let now = Utc::now();
        let now_fixed = now.fixed_offset();
        let limits = RetentionSafetyLimits::default();

        // Recover zombie `awaiting_downgrade_import` candidates whose replacement target was deleted.
        let zombie_ids: Vec<i64> = retention_candidates::Entity::find()
            .filter(
                retention_candidates::Column::State
                    .eq(RetentionCandidateState::AwaitingDowngradeImport.as_str()),
            )
            .filter(retention_candidates::Column::ReplacementTargetId.is_null())
            .all(self.db.read().conn())
            .await?
            .into_iter()
            .map(|c| c.id)
            .collect();
        if !zombie_ids.is_empty() {
            self.db
                .write_tx_retry(|tx| {
                    let zombie_ids = zombie_ids.clone();
                    Box::pin(async move {
                        for zid in zombie_ids {
                            if let Some(row) = retention_candidates::Entity::find_by_id(zid)
                                .one(tx)
                                .await?
                            {
                                let mut am: retention_candidates::ActiveModel = row.into();
                                am.state = Set(RetentionCandidateState::LeavingSoon
                                    .as_str()
                                    .to_string());
                                am.scheduled_action_at = Set(now_fixed);
                                am.update(tx).await?;
                            }
                        }
                        Ok::<_, CoreError>(())
                    })
                })
                .await?;
        }

        let conn = self.db.read().conn();
        let due_rows = retention_candidates::Entity::find()
            .order_by_asc(retention_candidates::Column::ScheduledActionAt)
            .order_by_asc(retention_candidates::Column::Id)
            .all(conn)
            .await?
            .into_iter()
            .filter(|c| {
                (c.state == RetentionCandidateState::LeavingSoon.as_str()
                    && c.scheduled_action_at.to_utc() <= now)
                    || (c.state == RetentionCandidateState::AwaitingDowngradeImport.as_str()
                        && c.replacement_target_id.is_some())
            })
            .collect::<Vec<_>>();
        if due_rows.is_empty() {
            return Ok(summary);
        }

        let rule_ids: Vec<i64> = due_rows
            .iter()
            .map(|c| c.rule_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let rules_by_id: HashMap<i64, retention_rules::Model> = retention_rules::Entity::find()
            .filter(retention_rules::Column::Id.is_in(rule_ids))
            .all(conn)
            .await?
            .into_iter()
            .map(|r| (r.id, r))
            .collect();

        // Gate 1 (execution-time): watch-sync freshness for rules referencing watch predicates.
        let enabled_servers = self.media_servers.enabled_clients().await?;
        let watch_server_ids: Vec<i64> = enabled_servers
            .iter()
            .filter(|(_, st, _, _)| media_server_capabilities(*st).supports_watch_activity)
            .map(|(id, _, _, _)| *id)
            .collect();
        let watch_sync_healthy = if watch_server_ids.is_empty() {
            false
        } else {
            let cursors: HashMap<String, media_watch_sync_cursors::Model> =
                media_watch_sync_cursors::Entity::find()
                    .all(conn)
                    .await?
                    .into_iter()
                    .map(|c| (c.source_key.clone(), c))
                    .collect();
            let max_age = Duration::hours(limits.max_watch_sync_staleness_hours);
            watch_server_ids.iter().all(|sid| {
                cursors
                    .get(&format!("server:{sid}"))
                    .is_some_and(|c| {
                        c.last_sync_ok
                            && c.last_sync_at
                                .is_some_and(|t| now - t.to_utc() <= max_age)
                    })
            })
        };

        // Gate 3 (execution-time): fail closed if live active-sessions check errors.
        let mut active_keys: HashSet<(String, String)> = HashSet::new();
        for (sid, st, _, client) in enabled_servers {
            if !media_server_capabilities(st).supports_watch_activity {
                continue;
            }
            match client.fetch_active_sessions().await {
                Ok(sessions) => {
                    for s in sessions {
                        if let Some(id) = s.tmdb_id {
                            let p = if s.media_type == "movie" {
                                "tmdb_movie"
                            } else {
                                "tmdb_tv"
                            };
                            active_keys.insert((p.to_string(), id.to_string()));
                        }
                        if let Some(id) = s.tvdb_id {
                            active_keys.insert(("tvdb".to_string(), id.to_string()));
                        }
                        if let Some(iid) = s.imdb_id {
                            active_keys.insert(("imdb".to_string(), iid));
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        server_id = sid,
                        error = %redact_secrets_in_text(&err.to_string()),
                        "retention execute deferred: active-sessions check failed"
                    );
                    summary.errors_count += 1;
                    return Ok(summary);
                }
            }
        }
        let mut streaming_media_ids: HashSet<i64> = HashSet::new();
        if !active_keys.is_empty() {
            let ext_ids: Vec<String> = active_keys
                .iter()
                .map(|(_, id)| id.clone())
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            for chunk in ext_ids.chunks(400) {
                for r in media_external_ids::Entity::find()
                    .filter(media_external_ids::Column::ExternalId.is_in(chunk.to_vec()))
                    .all(conn)
                    .await?
                {
                    if active_keys.contains(&(r.provider, r.external_id)) {
                        streaming_media_ids.insert(r.media_item_id);
                    }
                }
            }
        }
        let due_media_ids: Vec<i64> = due_rows
            .iter()
            .map(|c| c.media_item_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let mut in_progress_media: HashSet<i64> = HashSet::new();
        let in_prog_cutoff = now - Duration::days(limits.in_progress_guard_days);
        for chunk in due_media_ids.chunks(400) {
            for ws in media_watch_state::Entity::find()
                .filter(media_watch_state::Column::MediaItemId.is_in(chunk.to_vec()))
                .all(conn)
                .await?
            {
                if ws.in_progress && ws.updated_at.to_utc() >= in_prog_cutoff {
                    in_progress_media.insert(ws.media_item_id);
                }
            }
        }

        // Gate 4 (execution-time): active seeding targets.
        let seeding_targets: HashSet<i64> = tracked_downloads::Entity::find()
            .filter(tracked_downloads::Column::State.eq("imported_seeding"))
            .all(conn)
            .await?
            .into_iter()
            .filter_map(|td| td.version_target_id)
            .collect();

        let root_paths: HashMap<i64, String> = root_folders::Entity::find()
            .all(conn)
            .await?
            .into_iter()
            .map(|r| (r.id, r.path))
            .collect();

        let rescued_ids = self.rescued_candidate_ids(&due_rows, &rules_by_id).await?;
        for cand in due_rows {
            if cancel.is_cancelled() {
                break;
            }
            if rescued_ids.contains(&cand.id) {
                summary.rescued_count += 1;
                let cid = cand.id;
                let _ = self
                    .db
                    .write_tx_retry(|tx| {
                        Box::pin(async move {
                            retention_candidates::Entity::delete_by_id(cid)
                                .exec(tx)
                                .await?;
                            Ok::<_, CoreError>(())
                        })
                    })
                    .await;
                continue;
            }
            let Some(rule_model) = rules_by_id.get(&cand.rule_id) else {
                continue;
            };
            if !rule_model.enabled || rule_model.dry_run {
                continue;
            }
            let rule_view = model_to_view(rule_model.clone());
            // Gate 1 check per rule.
            if rule_view.rule.conditions.uses_watch_predicates() && !watch_sync_healthy {
                continue;
            }
            // Gate 3 check per candidate.
            if streaming_media_ids.contains(&cand.media_item_id)
                || in_progress_media.contains(&cand.media_item_id)
            {
                continue;
            }
            let Some(target) = version_targets::Entity::find_by_id(cand.version_target_id)
                .one(self.db.read().conn())
                .await?
            else {
                let cid = cand.id;
                let _ = self
                    .db
                    .write_tx_retry(|tx| {
                        Box::pin(async move {
                            retention_candidates::Entity::delete_by_id(cid)
                                .exec(tx)
                                .await?;
                            Ok::<_, CoreError>(())
                        })
                    })
                    .await;
                continue;
            };
            // Gate 2 check: canonical non-empty root folder for target with files.
            let Some(root_str) = root_paths.get(&target.root_folder_id).cloned() else {
                continue;
            };
            let target_has_files = target.file_count > 0;
            let mount_ok = tokio::task::spawn_blocking(move || {
                let p = std::path::PathBuf::from(root_str);
                let Ok(canon) = std::fs::canonicalize(&p) else {
                    return false;
                };
                let Ok(mut entries) = std::fs::read_dir(&canon) else {
                    return false;
                };
                !target_has_files || entries.next().is_some()
            })
            .await
            .unwrap_or(false);
            if !mount_ok {
                continue;
            }
            // Gate 4 check: defer hardlinked actively seeding targets when configured.
            if rule_view.rule.respect_active_seeding && seeding_targets.contains(&target.id) {
                let files_check = media_files::Entity::find()
                    .filter(media_files::Column::VersionTargetId.eq(target.id))
                    .all(self.db.read().conn())
                    .await?;
                let root_dir = std::path::PathBuf::from(
                    root_paths.get(&target.root_folder_id).cloned().unwrap_or_default(),
                );
                let folder_path = target.folder_path.clone();
                let rels: Vec<String> = files_check.into_iter().map(|f| f.relative_path).collect();
                let has_hardlink = tokio::task::spawn_blocking(move || {
                    rels.into_iter().any(|rel| {
                        let fp = resolve_retention_file_path(&root_dir, &folder_path, &rel);
                        std::fs::metadata(&fp)
                            .map(|m| file_nlink_exec(&m) > 1)
                            .unwrap_or(false)
                    })
                })
                .await
                .unwrap_or(true);
                if has_hardlink {
                    continue;
                }
            }
            let Some(item) = media_items::Entity::find_by_id(target.media_item_id)
                .one(self.db.read().conn())
                .await?
            else {
                continue;
            };

            let action_res: Result<Option<(i32, u64, Value)>, CoreError> = match rule_view
                .rule
                .action_kind
            {
                RetentionActionKind::DowngradeToSibling => {
                    let ensure_profile = rule_view.rule.action_config.ensure_sibling_profile_id;
                    let sibling_cands = version_targets::Entity::find()
                        .filter(version_targets::Column::MediaItemId.eq(target.media_item_id))
                        .filter(version_targets::Column::Id.ne(target.id))
                        .filter(version_targets::Column::FileCount.gt(0))
                        .all(self.db.read().conn())
                        .await?;
                    let mut sibling = None;
                    for s in sibling_cands {
                        if !ensure_profile
                            .is_none_or(|pid| s.quality_profile_id == Some(pid.as_i64()))
                        {
                            continue;
                        }
                        if sibling_covers_source_target_conn(
                            self.db.read().conn(),
                            target.id,
                            &item.media_type,
                            &s,
                        )
                        .await?
                        {
                            sibling = Some(s);
                            break;
                        }
                    }
                    if let Some(sib) = sibling {
                        let files_cnt = target.file_count;
                        let freed = cand.reclaimable_bytes.max(0) as u64;
                        if rule_view.rule.keep_unmonitored_target {
                            self.recycle_target_files(targets_svc, target.id).await?;
                            targets_svc
                                .set_target_monitored(VersionTargetId::new(target.id), false)
                                .await?;
                        } else {
                            // Never add an import exclusion on DowngradeToSibling — the downgraded
                            // sibling intentionally remains in the library.
                            targets_svc
                                .delete_target(VersionTargetId::new(target.id), true, false)
                                .await?;
                        }
                        summary.downgraded_count += 1;
                        Ok(Some((
                            files_cnt,
                            freed,
                            json!({ "sibling_target_id": sib.id }),
                        )))
                    } else if cand.state == RetentionCandidateState::LeavingSoon.as_str()
                        && let Some(profile_id) = ensure_profile
                    {
                        match self
                            .ensure_downgrade_sibling(
                                targets_svc,
                                &target,
                                profile_id,
                                rule_view.rule.action_config.ensure_sibling_library_id,
                            )
                            .await
                        {
                            Ok(sib_id) => {
                                let cid = cand.id;
                                self.db
                                    .write_tx_retry(|tx| {
                                        Box::pin(async move {
                                            if let Some(row) =
                                                retention_candidates::Entity::find_by_id(cid)
                                                    .one(tx)
                                                    .await?
                                            {
                                                let mut am: retention_candidates::ActiveModel =
                                                    row.into();
                                                am.state = Set(
                                                    RetentionCandidateState::AwaitingDowngradeImport
                                                        .as_str()
                                                        .to_string(),
                                                );
                                                am.replacement_target_id = Set(Some(sib_id));
                                                am.update(tx).await?;
                                            }
                                            Ok::<_, CoreError>(())
                                        })
                                    })
                                    .await?;
                                summary.awaiting_downgrade_count += 1;
                                Ok(None)
                            }
                            Err(e) => Err(e),
                        }
                    } else {
                        Ok(None)
                    }
                }
                RetentionActionKind::PruneTarget => {
                    let is_movie_or_ended = item.media_type == "movie"
                        || item.status.eq_ignore_ascii_case("ended");
                    let files_cnt = target.file_count;
                    let freed = cand.reclaimable_bytes.max(0) as u64;
                    if is_movie_or_ended && !rule_view.rule.keep_unmonitored_target {
                        targets_svc
                            .delete_target(
                                VersionTargetId::new(target.id),
                                true,
                                rule_view.rule.add_import_exclusion,
                            )
                            .await?;
                        summary.pruned_count += 1;
                        Ok(Some((files_cnt, freed, json!({ "ghost_free": true }))))
                    } else {
                        let recycled = self.recycle_target_files(targets_svc, target.id).await?;
                        targets_svc
                            .set_target_monitored(VersionTargetId::new(target.id), false)
                            .await?;
                        summary.pruned_count += 1;
                        Ok(Some((
                            recycled as i32,
                            freed,
                            json!({ "kept_unmonitored": true }),
                        )))
                    }
                }
                RetentionActionKind::RollingSeriesWindow => {
                    let keep_n = rule_view
                        .rule
                        .action_config
                        .keep_newest_episodes
                        .unwrap_or(15) as usize;
                    match self
                        .execute_rolling_window(targets_svc, target.id, item.id, keep_n)
                        .await
                    {
                        Ok((recycled, freed)) => {
                            summary.rolling_pruned_count += 1;
                            Ok(Some((
                                recycled as i32,
                                freed,
                                json!({ "keep_newest_episodes": keep_n }),
                            )))
                        }
                        Err(e) => Err(e),
                    }
                }
            };

            match action_res {
                Ok(Some((files_recycled, freed_bytes, details))) => {
                    summary.freed_bytes = summary.freed_bytes.saturating_add(freed_bytes);
                    let cid = cand.id;
                    let rule_id = rule_view.id;
                    let rule_name = rule_view.name.clone();
                    let media_item_id = item.id;
                    let title = item.title.clone();
                    let media_type = item.media_type.clone();
                    let action_kind = rule_view.rule.action_kind.as_str().to_string();
                    let details_json = details.to_string();
                    self.db
                        .write_tx_retry(|tx| {
                            let rule_name = rule_name.clone();
                            let title = title.clone();
                            let media_type = media_type.clone();
                            let action_kind = action_kind.clone();
                            let details_json = details_json.clone();
                            Box::pin(async move {
                                retention_history::ActiveModel {
                                    rule_id: Set(Some(rule_id)),
                                    rule_name: Set(rule_name),
                                    media_item_id: Set(Some(media_item_id)),
                                    title: Set(title),
                                    media_type: Set(media_type),
                                    action_kind: Set(action_kind),
                                    freed_bytes: Set(freed_bytes.min(i64::MAX as u64) as i64),
                                    files_recycled: Set(files_recycled),
                                    details_json: Set(details_json),
                                    executed_at: Set(now_fixed),
                                    ..Default::default()
                                }
                                .insert(tx)
                                .await?;
                                retention_candidates::Entity::delete_by_id(cid)
                                    .exec(tx)
                                    .await?;
                                Ok::<_, CoreError>(())
                            })
                        })
                        .await?;
                }
                Ok(None) => {}
                Err(err) => {
                    summary.errors_count += 1;
                    let msg = redact_secrets_in_text(&err.to_string());
                    tracing::warn!(
                        candidate_id = cand.id,
                        rule_id = rule_view.id,
                        error = %msg,
                        "retention candidate execution failed"
                    );
                }
            }
        }
        Ok(summary)
    }

    async fn recycle_target_files(
        &self,
        targets_svc: &crate::targets::TargetService,
        target_id: i64,
    ) -> Result<usize, CoreError> {
        let files = media_files::Entity::find()
            .filter(media_files::Column::VersionTargetId.eq(target_id))
            .all(self.db.read().conn())
            .await?;
        let mut count = 0usize;
        for mf in files {
            targets_svc
                .remove_media_file(MediaFileId::new(mf.id))
                .await?;
            count += 1;
        }
        Ok(count)
    }

    async fn execute_rolling_window(
        &self,
        targets_svc: &crate::targets::TargetService,
        target_id: i64,
        media_item_id: i64,
        keep_newest: usize,
    ) -> Result<(usize, u64), CoreError> {
        let conn = self.db.read().conn();
        let files = media_files::Entity::find()
            .filter(media_files::Column::VersionTargetId.eq(target_id))
            .all(conn)
            .await?;
        let file_ids: Vec<i64> = files.iter().map(|f| f.id).collect();
        let mut eps_by_file: HashMap<i64, Vec<i64>> = HashMap::new();
        let mut owned_ep_ids: HashSet<i64> = HashSet::new();
        for chunk in file_ids.chunks(400) {
            for link in media_file_episodes::Entity::find()
                .filter(media_file_episodes::Column::MediaFileId.is_in(chunk.to_vec()))
                .all(conn)
                .await?
            {
                owned_ep_ids.insert(link.episode_id);
                eps_by_file
                    .entry(link.media_file_id)
                    .or_default()
                    .push(link.episode_id);
            }
        }

        // Only rank downloaded, non-special (season > 0) episodes so unaired metadata never wipes
        // all downloaded files on disk.
        let eps: Vec<episodes::Model> = episodes::Entity::find()
            .filter(episodes::Column::MediaItemId.eq(media_item_id))
            .filter(episodes::Column::SeasonNumber.gt(0))
            .order_by_desc(episodes::Column::SeasonNumber)
            .order_by_desc(episodes::Column::EpisodeNumber)
            .order_by_desc(episodes::Column::Id)
            .all(conn)
            .await?
            .into_iter()
            .filter(|e| owned_ep_ids.contains(&e.id))
            .collect();
        if eps.len() <= keep_newest {
            return Ok((0, 0));
        }
        let kept_ids: HashSet<i64> = eps.iter().take(keep_newest).map(|e| e.id).collect();
        let older_ids: HashSet<i64> = eps.iter().skip(keep_newest).map(|e| e.id).collect();

        let mut recycled = 0usize;
        let mut freed = 0u64;
        for mf in files {
            let Some(linked) = eps_by_file.get(&mf.id) else {
                continue;
            };
            if linked.iter().any(|eid| kept_ids.contains(eid)) {
                continue;
            }
            if linked.iter().any(|eid| older_ids.contains(eid)) {
                targets_svc
                    .remove_media_file(MediaFileId::new(mf.id))
                    .await?;
                recycled += 1;
                freed = freed.saturating_add(mf.size_bytes.max(0) as u64);
            }
        }

        let older_typed: Vec<EpisodeId> = older_ids.into_iter().map(EpisodeId::new).collect();
        if !older_typed.is_empty() {
            targets_svc
                .set_episode_monitoring(VersionTargetId::new(target_id), &older_typed, false)
                .await?;
        }
        Ok((recycled, freed))
    }

    async fn ensure_downgrade_sibling(
        &self,
        targets_svc: &crate::targets::TargetService,
        source: &version_targets::Model,
        profile_id: QualityProfileId,
        dest_library_override: Option<LibraryId>,
    ) -> Result<i64, CoreError> {
        let dest_lib_id = dest_library_override
            .map(|l| l.as_i64())
            .unwrap_or(source.library_id);
        let root = root_folders::Entity::find()
            .filter(root_folders::Column::LibraryId.eq(dest_lib_id))
            .order_by_asc(root_folders::Column::Id)
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| {
                CoreError::validation(
                    format!("Destination library {dest_lib_id} has no root folder configured"),
                    Some("ensure_sibling_library_id"),
                )
            })?;
        // Reuse any existing 0-file sibling matching (media_item_id, profile_id) instead of
        // failing with 409 Conflict on retries or previously requested targets.
        let existing_sibling = version_targets::Entity::find()
            .filter(version_targets::Column::MediaItemId.eq(source.media_item_id))
            .filter(version_targets::Column::Id.ne(source.id))
            .filter(version_targets::Column::QualityProfileId.eq(profile_id.as_i64()))
            .order_by_asc(version_targets::Column::Id)
            .one(self.db.read().conn())
            .await?;
        let sibling_id = if let Some(sib) = existing_sibling {
            if !sib.monitored {
                targets_svc
                    .set_target_monitored(VersionTargetId::new(sib.id), true)
                    .await?;
            }
            VersionTargetId::new(sib.id)
        } else {
            let folder_path = if dest_lib_id == source.library_id {
                format!("{} [profile-{}]", source.folder_path, profile_id.as_i64())
            } else {
                source.folder_path.clone()
            };
            let created = targets_svc
                .create_target(CreateVersionTargetInput {
                    media_item_id: MediaItemId::new(source.media_item_id),
                    library_id: LibraryId::new(dest_lib_id),
                    root_folder_id: RootFolderId::new(root.id),
                    label: format!("{} (Downgrade)", source.label),
                    folder_path,
                    quality_profile_id: Some(profile_id),
                    monitored: true,
                    monitor_preset: MonitorPreset::All,
                    monitor_new_items: MonitorNewItems::All,
                    edition: None,
                    preferred_language: source.preferred_language.clone(),
                    minimum_availability: MinimumAvailability::Released,
                    use_season_folders: source.use_season_folders,
                    source_kind: SourceKind::Manual,
                    tag_ids: Vec::new(),
                    inherit_library_defaults: false,
                    inherit_library_default_tags: Some(false),
                })
                .await?;
            created.summary.id
        };
        if let Some(ref jobs) = self.jobs {
            let _ = jobs
                .enqueue(EnqueueJobRequest {
                    kind: "target_search".to_string(),
                    queue_class: QueueClass::ExternalApi,
                    dedup_key: Some(target_search_dedup_key(sibling_id)),
                    priority: 0,
                    payload: json!({ "version_target_id": sibling_id.as_i64() }),
                    max_attempts: 3,
                    created_by_user_id: None,
                })
                .await;
        }
        Ok(sibling_id.as_i64())
    }
}

#[cfg(unix)]
fn file_nlink_exec(meta: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.nlink()
}

#[cfg(not(unix))]
fn file_nlink_exec(_meta: &std::fs::Metadata) -> u64 {
    1
}

pub struct RetentionEvaluateJobHandler;

#[async_trait]
impl JobHandler for RetentionEvaluateJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let summary = ctx
            .runtime
            .retention
            .evaluate_all_rules(&ctx.cancel)
            .await
            .map_err(|e| anyhow::anyhow!("{}", redact_secrets_in_text(&e.to_string())))?;
        Ok(Some(json!({
            "summary": summary,
            "message": format!(
                "Evaluated {} rule(s): staged {}, rescued {}, halted {}",
                summary.rules_evaluated,
                summary.candidates_staged,
                summary.rescued_count,
                summary.rules_halted
            ),
        })))
    }
}

pub struct RetentionExecuteJobHandler;

#[async_trait]
impl JobHandler for RetentionExecuteJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let summary = ctx
            .runtime
            .retention
            .execute_due_candidates(&ctx.cancel)
            .await
            .map_err(|e| anyhow::anyhow!("{}", redact_secrets_in_text(&e.to_string())))?;
        Ok(Some(json!({
            "summary": summary,
            "message": format!(
                "Executed retention: pruned {}, downgraded {}, awaiting {}, rolling {}, rescued {}, errors {}",
                summary.pruned_count,
                summary.downgraded_count,
                summary.awaiting_downgrade_count,
                summary.rolling_pruned_count,
                summary.rescued_count,
                summary.errors_count
            ),
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_retention_file_path;

    #[test]
    fn resolve_retention_file_path_handles_standalone_movie_and_folder_targets() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let standalone = tmp.path().join("Standalone.mkv");
        std::fs::write(&standalone, b"movie").expect("write standalone");
        assert_eq!(
            resolve_retention_file_path(tmp.path(), "Standalone.mkv", "Standalone.mkv"),
            standalone
        );

        let folder = tmp.path().join("Folder Movie (2024)");
        std::fs::create_dir_all(&folder).expect("mkdir");
        let nested = folder.join("Folder Movie (2024).mkv");
        std::fs::write(&nested, b"movie").expect("write nested");
        assert_eq!(
            resolve_retention_file_path(
                tmp.path(),
                "Folder Movie (2024)",
                "Folder Movie (2024).mkv"
            ),
            nested
        );
    }
}
