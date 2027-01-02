//! Version-target monitor preset application and per-episode monitoring toggles.
//!
//! Owns `TargetService::apply_monitor_preset`, `TargetService::set_episode_monitoring`, and
//! `apply_monitor_preset_to_episodes_in_tx` over `version_targets` and `version_target_episodes`.
//! Does *not* own pure preset evaluation rules (`catalog::evaluate_monitor_preset`).
//! Invariants: backfills missing `version_target_episodes` rows as unmonitored before toggling,
//! recomputes target rollups inside `write_tx`, and publishes `DomainEvent::MediaUpdated` post-commit.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use marquee_domain::{EpisodeId, MediaItemId, MonitorPreset, QualityProfileId, VersionTargetId};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QuerySelect, Set,
};

use marquee_db::PgLockExt;
use marquee_db::entities::{episodes, version_target_episodes, version_targets};
use marquee_db::rollups::{load_domain_quality_profile_in_tx, recompute_target_rollups};

use crate::catalog::evaluate_monitor_preset;
use crate::error::CoreError;
use crate::events::DomainEvent;
use super::{MAX_BATCH_INPUT, TargetService};
use super::types::VersionTargetDetail;

impl TargetService {
    /// Toggles `version_targets.monitored` cleanly inside a write transaction and publishes
    /// `DomainEvent::MediaUpdated` post-commit.
    pub async fn set_target_monitored(
        &self,
        target_id: VersionTargetId,
        monitored: bool,
    ) -> Result<(), CoreError> {
        let now = Utc::now().fixed_offset();
        let ruleset = self.quality.compiled_ruleset().await?;
        let target_hooks = self.target_hooks.clone();
        let (media_item_id, hook_events) = self
            .db
            .write_tx_retry(|tx| {
                let ruleset = std::sync::Arc::clone(&ruleset);
                let target_hooks = target_hooks.clone();
                Box::pin(async move {
                    let Some(target) = version_targets::Entity::find_by_id(target_id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Version target {} not found",
                            target_id.as_i64()
                        )));
                    };
                    let item_id = target.media_item_id;
                    let profile = match target.quality_profile_id {
                        Some(pid) => {
                            load_domain_quality_profile_in_tx(tx, QualityProfileId::new(pid))
                                .await?
                        }
                        None => None,
                    };
                    let mut active: version_targets::ActiveModel = target.into();
                    active.monitored = Set(monitored);
                    active.updated_at = Set(now);
                    active.update(tx).await?;
                    recompute_target_rollups(tx, target_id, profile.as_ref(), Some(ruleset.as_ref()))
                        .await?;
                    let mut hook_events = Vec::new();
                    for hook in &target_hooks {
                        hook_events.extend(hook.on_target_changed_tx(tx, target_id).await?);
                    }
                    Ok::<_, CoreError>((item_id, hook_events))
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: MediaItemId::new(media_item_id),
            reason: "target.updated".to_string(),
        });
        for ev in hook_events {
            self.events.publish(ev);
        }
        Ok(())
    }

    pub async fn apply_monitor_preset(
        &self,
        target_id: VersionTargetId,
        preset: MonitorPreset,
    ) -> Result<VersionTargetDetail, CoreError> {
        let ruleset = self.quality.compiled_ruleset().await?;
        let now_utc = Utc::now();
        let now = now_utc.fixed_offset();

        let media_item_id = self
            .db
            .write_tx(|tx| {
                let ruleset = Arc::clone(&ruleset);
                Box::pin(async move {
                    let Some(target) = version_targets::Entity::find_by_id(target_id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Version target {} not found",
                            target_id.as_i64()
                        )));
                    };
                    let item_id = target.media_item_id;
                    let profile = match target.quality_profile_id {
                        Some(pid) => {
                            load_domain_quality_profile_in_tx(tx, QualityProfileId::new(pid))
                                .await?
                        }
                        None => None,
                    };
                    let was_monitored = target.monitored;
                    let mut active: version_targets::ActiveModel = target.into();
                    active.monitor_preset = Set(preset.as_str().to_string());
                    if preset != MonitorPreset::None && !was_monitored {
                        active.monitored = Set(true);
                    }
                    active.updated_at = Set(now);
                    active.update(tx).await?;

                    apply_monitor_preset_to_episodes_in_tx(
                        tx,
                        target_id.as_i64(),
                        item_id,
                        preset,
                        now_utc,
                    )
                    .await?;

                    recompute_target_rollups(tx, target_id, profile.as_ref(), Some(ruleset.as_ref()))
                        .await?;
                    Ok::<_, CoreError>(MediaItemId::new(item_id))
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id,
            reason: "target.monitor_preset_applied".to_string(),
        });

        self.get_target(target_id).await
    }

    pub async fn set_episode_monitoring(
        &self,
        target_id: VersionTargetId,
        episode_ids: &[EpisodeId],
        monitored: bool,
    ) -> Result<VersionTargetDetail, CoreError> {
        self.set_episode_monitoring_with_parent_flag(target_id, episode_ids, monitored, true)
            .await
    }

    pub async fn set_episode_monitoring_with_parent_flag(
        &self,
        target_id: VersionTargetId,
        episode_ids: &[EpisodeId],
        monitored: bool,
        allow_enable_target: bool,
    ) -> Result<VersionTargetDetail, CoreError> {
        let raw_ep_ids: Vec<i64> = episode_ids
            .iter()
            .map(|id| id.as_i64())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if raw_ep_ids.len() > MAX_BATCH_INPUT {
            return Err(CoreError::validation(
                format!("episode_ids cannot exceed {MAX_BATCH_INPUT} items"),
                Some("episode_ids"),
            ));
        }
        self.set_episode_monitoring_inner(target_id, raw_ep_ids, monitored, allow_enable_target)
            .await
    }

    /// Single-transaction episode monitoring updater used by both bounded HTTP batch endpoints
    /// and internal full-season / multi-season helpers (all internal SQL is already chunked).
    async fn set_episode_monitoring_inner(
        &self,
        target_id: VersionTargetId,
        raw_ep_ids: Vec<i64>,
        monitored: bool,
        allow_enable_target: bool,
    ) -> Result<VersionTargetDetail, CoreError> {
        let ruleset = self.quality.compiled_ruleset().await?;

        let media_item_id = self
            .db
            .write_tx_retry(|tx| {
                let raw_ep_ids = raw_ep_ids.clone();
                let ruleset = Arc::clone(&ruleset);
                Box::pin(async move {
                    let Some(target) = version_targets::Entity::find_by_id(target_id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Version target {} not found",
                            target_id.as_i64()
                        )));
                    };
                    let profile = match target.quality_profile_id {
                        Some(pid) => {
                            load_domain_quality_profile_in_tx(tx, QualityProfileId::new(pid))
                                .await?
                        }
                        None => None,
                    };
                    if !raw_ep_ids.is_empty() {
                        // Update existing VTEs first; only backfill missing VTE rows for `raw_ep_ids`
                        // to avoid full-series scans on every single-episode monitoring toggle.
                        let mut rows_affected = 0u64;
                        for chunk in raw_ep_ids.chunks(400) {
                            let res = version_target_episodes::Entity::update_many()
                                .col_expr(
                                    version_target_episodes::Column::Monitored,
                                    Expr::value(monitored),
                                )
                                .filter(
                                    version_target_episodes::Column::VersionTargetId
                                        .eq(target_id.as_i64()),
                                )
                                .filter(
                                    version_target_episodes::Column::EpisodeId
                                        .is_in(chunk.to_vec()),
                                )
                                .exec(tx)
                                .await?;
                            rows_affected = rows_affected.saturating_add(res.rows_affected);
                        }
                        if (rows_affected as usize) < raw_ep_ids.len() {
                            let mut valid_ep_ids = Vec::new();
                            for chunk in raw_ep_ids.chunks(400) {
                                let rows: Vec<i64> = episodes::Entity::find()
                                    .select_only()
                                    .column(episodes::Column::Id)
                                    .filter(episodes::Column::MediaItemId.eq(target.media_item_id))
                                    .filter(episodes::Column::Id.is_in(chunk.to_vec()))
                                    .into_tuple()
                                    .all(tx)
                                    .await?;
                                valid_ep_ids.extend(rows);
                            }
                            let missing_models: Vec<version_target_episodes::ActiveModel> =
                                valid_ep_ids
                                    .into_iter()
                                    .map(|ep_id| version_target_episodes::ActiveModel {
                                        version_target_id: Set(target_id.as_i64()),
                                        episode_id: Set(ep_id),
                                        monitored: Set(monitored),
                                        has_file: Set(false),
                                        cutoff_met: Set(false),
                                    })
                                    .collect();
                            // 5 columns per row => 150 rows keeps SQLite bind params <= 750.
                            for chunk in missing_models.chunks(150) {
                                match version_target_episodes::Entity::insert_many(chunk.to_vec())
                                    .on_conflict_do_nothing()
                                    .exec(tx)
                                    .await
                                {
                                    Ok(ins) => {
                                        if matches!(ins, sea_orm::TryInsertResult::Inserted(_)) {
                                            rows_affected = rows_affected.saturating_add(1);
                                        }
                                    }
                                    Err(sea_orm::DbErr::RecordNotInserted) => {}
                                    Err(e) => return Err(e.into()),
                                }
                            }
                        }

                        if allow_enable_target && monitored && rows_affected > 0 && !target.monitored {
                            let mut active: version_targets::ActiveModel = target.clone().into();
                            active.monitored = Set(true);
                            active.updated_at = Set(Utc::now().fixed_offset());
                            active.update(tx).await?;
                        }
                    }
                    recompute_target_rollups(tx, target_id, profile.as_ref(), Some(ruleset.as_ref()))
                        .await?;
                    Ok::<_, CoreError>(MediaItemId::new(target.media_item_id))
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id,
            reason: "target.episodes_monitoring_updated".to_string(),
        });

        self.get_target(target_id).await
    }

    pub async fn set_season_monitoring(
        &self,
        target_id: VersionTargetId,
        season_number: i32,
        monitored: bool,
    ) -> Result<VersionTargetDetail, CoreError> {
        self.set_season_monitoring_with_parent_flag(target_id, season_number, monitored, true)
            .await
    }

    pub async fn set_season_monitoring_with_parent_flag(
        &self,
        target_id: VersionTargetId,
        season_number: i32,
        monitored: bool,
        allow_enable_target: bool,
    ) -> Result<VersionTargetDetail, CoreError> {
        let conn = self.db.read().conn();
        let Some(target_ro) = version_targets::Entity::find_by_id(target_id.as_i64())
            .one(conn)
            .await?
        else {
            return Err(CoreError::NotFound(format!(
                "Version target {} not found",
                target_id.as_i64()
            )));
        };
        let ep_ids: Vec<EpisodeId> = episodes::Entity::find()
            .filter(episodes::Column::MediaItemId.eq(target_ro.media_item_id))
            .filter(episodes::Column::SeasonNumber.eq(season_number))
            .all(conn)
            .await?
            .into_iter()
            .map(|e| EpisodeId::new(e.id))
            .collect();
        if ep_ids.is_empty() {
            return self.get_target(target_id).await;
        }
        let raw_ep_ids: Vec<i64> = ep_ids
            .iter()
            .map(|id| id.as_i64())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        self.set_episode_monitoring_inner(target_id, raw_ep_ids, monitored, allow_enable_target)
            .await
    }

    /// Enables or disables monitoring across multiple seasons in a single batched operation
    /// (avoids N+1 write transactions during multi-season request fulfillment).
    pub async fn set_seasons_monitoring(
        &self,
        target_id: VersionTargetId,
        season_numbers: &[i32],
        monitored: bool,
    ) -> Result<VersionTargetDetail, CoreError> {
        if season_numbers.is_empty() {
            return self.get_target(target_id).await;
        }
        let conn = self.db.read().conn();
        let Some(target_ro) = version_targets::Entity::find_by_id(target_id.as_i64())
            .one(conn)
            .await?
        else {
            return Err(CoreError::NotFound(format!(
                "Version target {} not found",
                target_id.as_i64()
            )));
        };
        let mut ep_ids = Vec::new();
        for chunk in season_numbers.chunks(500) {
            let rows: Vec<i64> = episodes::Entity::find()
                .select_only()
                .column(episodes::Column::Id)
                .filter(episodes::Column::MediaItemId.eq(target_ro.media_item_id))
                .filter(episodes::Column::SeasonNumber.is_in(chunk.to_vec()))
                .into_tuple()
                .all(conn)
                .await?;
            ep_ids.extend(rows.into_iter().map(EpisodeId::new));
        }
        if ep_ids.is_empty() {
            return self.get_target(target_id).await;
        }
        let raw_ep_ids: Vec<i64> = ep_ids
            .iter()
            .map(|id| id.as_i64())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        self.set_episode_monitoring_inner(target_id, raw_ep_ids, monitored, true)
            .await
    }
}

pub(super) async fn apply_monitor_preset_to_episodes_in_tx(
    tx: &DatabaseTransaction,
    target_id: i64,
    media_item_id: i64,
    preset: MonitorPreset,
    now_utc: DateTime<Utc>,
) -> Result<(), CoreError> {
    let ep_rows = episodes::Entity::find()
        .filter(episodes::Column::MediaItemId.eq(media_item_id))
        .all(tx)
        .await?;
    if ep_rows.is_empty() {
        return Ok(());
    }
    let ep_map: HashMap<i64, episodes::Model> = ep_rows.into_iter().map(|e| (e.id, e)).collect();
    let latest_season = ep_map
        .values()
        .map(|e| e.season_number)
        .filter(|&s| s > 0)
        .max();

    let vtes: HashMap<i64, version_target_episodes::Model> =
        version_target_episodes::Entity::find()
            .filter(version_target_episodes::Column::VersionTargetId.eq(target_id))
            .all(tx)
            .await?
            .into_iter()
            .map(|v| (v.episode_id, v))
            .collect();
    let mut to_monitor: Vec<i64> = Vec::new();
    let mut to_unmonitor: Vec<i64> = Vec::new();
    let mut missing_models: Vec<version_target_episodes::ActiveModel> = Vec::new();
    for (ep_id, ep) in &ep_map {
        let has_file = vtes.get(ep_id).map(|v| v.has_file).unwrap_or(false);
        let new_mon = evaluate_monitor_preset(
            preset,
            ep.season_number,
            ep.episode_number,
            ep.air_date.as_deref(),
            ep.air_timestamp.map(|ts| ts.with_timezone(&Utc)),
            has_file,
            latest_season,
            now_utc,
        );
        if let Some(vte) = vtes.get(ep_id) {
            if vte.monitored != new_mon {
                if new_mon {
                    to_monitor.push(*ep_id);
                } else {
                    to_unmonitor.push(*ep_id);
                }
            }
        } else {
            missing_models.push(version_target_episodes::ActiveModel {
                version_target_id: Set(target_id),
                episode_id: Set(*ep_id),
                monitored: Set(new_mon),
                has_file: Set(false),
                cutoff_met: Set(false),
            });
        }
    }

    // 5 columns per row => 150 rows keeps SQLite bind params <= 750.
    for chunk in missing_models.chunks(150) {
        version_target_episodes::Entity::insert_many(chunk.to_vec())
            .on_conflict_do_nothing()
            .exec(tx)
            .await?;
    }

    for (mon_val, ep_ids) in [(true, to_monitor), (false, to_unmonitor)] {
        for chunk in ep_ids.chunks(400) {
            version_target_episodes::Entity::update_many()
                .col_expr(
                    version_target_episodes::Column::Monitored,
                    Expr::value(mon_val),
                )
                .filter(version_target_episodes::Column::VersionTargetId.eq(target_id))
                .filter(version_target_episodes::Column::EpisodeId.is_in(chunk.to_vec()))
                .exec(tx)
                .await?;
        }
    }

    Ok(())
}

