//! Retention rule CRUD with live-DB `system.settings` + `library.delete` anti-escalation.
//!
//! Owns `list_rules`, `get_rule`, `create_rule`, `update_rule`, `delete_rule`,
//! [`RetentionRuleView`], and [`SaveRetentionRuleInput`].
//! Invariants: `create_rule`, `update_rule`, and `delete_rule` reload live actor permissions
//! inside `write_tx_retry` via `IamService::resolve_live_principal_tx`; validates `grace_days`
//! (`0..=90`) and `trigger_free_gb < target_free_gb` for `disk_watermark` rules.

use chrono::{DateTime, Utc};
use marquee_db::PgLockExt;
use marquee_db::entities::{libraries, quality_profiles, retention_rules, tags};
use marquee_domain::{
    MAX_RETENTION_GRACE_DAYS, MIN_RETENTION_GRACE_DAYS, RetentionActionConfig,
    RetentionActionKind, RetentionConditions, RetentionRuleSpec, RetentionScope,
    RetentionTriggerMode,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, Set,
};
use serde::{Deserialize, Serialize};

use crate::auth::AuthPrincipal;
use crate::error::{CoreError, is_unique_violation};
use crate::iam::IamService;

use super::RetentionService;

const MAX_RULE_NAME_CHARS: usize = 128;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetentionRuleView {
    pub id: i64,
    pub name: String,
    pub enabled: bool,
    pub dry_run: bool,
    pub priority: i32,
    pub rule: RetentionRuleSpec,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SaveRetentionRuleInput {
    pub name: String,
    pub enabled: bool,
    pub dry_run: bool,
    pub priority: i32,
    pub rule: RetentionRuleSpec,
}

pub(super) fn model_to_view(m: retention_rules::Model) -> RetentionRuleView {
    let trigger_mode =
        RetentionTriggerMode::parse(&m.trigger_mode).unwrap_or(RetentionTriggerMode::Scheduled);
    let action_kind =
        RetentionActionKind::parse(&m.action_kind).unwrap_or(RetentionActionKind::PruneTarget);
    let scope: RetentionScope = serde_json::from_str(&m.scope_json).unwrap_or_default();
    let conditions: RetentionConditions =
        serde_json::from_str(&m.conditions_json).unwrap_or_default();
    let action_config: RetentionActionConfig =
        serde_json::from_str(&m.action_config_json).unwrap_or_default();
    RetentionRuleView {
        id: m.id,
        name: m.name,
        enabled: m.enabled,
        dry_run: m.dry_run,
        priority: m.priority,
        rule: RetentionRuleSpec {
            trigger_mode,
            trigger_free_gb: m.trigger_free_gb,
            target_free_gb: m.target_free_gb,
            grace_days: m.grace_days,
            scope,
            conditions,
            action_kind,
            keep_unmonitored_target: m.keep_unmonitored_target,
            action_config,
            add_import_exclusion: m.add_import_exclusion,
            respect_active_seeding: m.respect_active_seeding,
        },
        created_at: m.created_at.to_utc(),
        updated_at: m.updated_at.to_utc(),
    }
}

fn validate_input(input: &SaveRetentionRuleInput) -> Result<String, CoreError> {
    let name = input.name.trim().to_string();
    if name.is_empty() || name.chars().count() > MAX_RULE_NAME_CHARS {
        return Err(CoreError::validation(
            format!("name must be between 1 and {MAX_RULE_NAME_CHARS} characters"),
            Some("name"),
        ));
    }
    if !(MIN_RETENTION_GRACE_DAYS..=MAX_RETENTION_GRACE_DAYS).contains(&input.rule.grace_days) {
        return Err(CoreError::validation(
            format!(
                "grace_days must be between {MIN_RETENTION_GRACE_DAYS} and {MAX_RETENTION_GRACE_DAYS}"
            ),
            Some("grace_days"),
        ));
    }
    if input.rule.trigger_mode == RetentionTriggerMode::DiskWatermark {
        let (Some(trig), Some(target)) = (input.rule.trigger_free_gb, input.rule.target_free_gb)
        else {
            return Err(CoreError::validation(
                "trigger_free_gb and target_free_gb are required for disk_watermark rules",
                Some("trigger_free_gb"),
            ));
        };
        if trig <= 0 || target <= trig {
            return Err(CoreError::validation(
                "trigger_free_gb must be > 0 and target_free_gb must be greater than trigger_free_gb",
                Some("target_free_gb"),
            ));
        }
    }
    if input.rule.action_config.keep_newest_episodes == Some(0) {
        return Err(CoreError::validation(
            "keep_newest_episodes must be at least 1",
            Some("action_config.keep_newest_episodes"),
        ));
    }
    for mt in &input.rule.scope.media_types {
        if !matches!(
            mt.trim().to_ascii_lowercase().as_str(),
            "movie" | "series" | "anime"
        ) {
            return Err(CoreError::validation(
                format!("Invalid media_type '{mt}'; expected movie, series, or anime"),
                Some("scope.media_types"),
            ));
        }
    }
    let cond = &input.rule.conditions;
    if cond.min_imported_days.is_some_and(|d| d < 0)
        || cond.min_released_days.is_some_and(|d| d < 0)
        || cond.min_days_since_last_watch.is_some_and(|d| d < 0)
        || cond.series_abandoned_days.is_some_and(|d| d < 0)
    {
        return Err(CoreError::validation(
            "Day thresholds must be >= 0",
            Some("conditions"),
        ));
    }
    if cond.size_gb_above.is_some_and(|s| !s.is_finite() || s < 0.0) {
        return Err(CoreError::validation(
            "size_gb_above must be finite and >= 0",
            Some("conditions.size_gb_above"),
        ));
    }
    if cond
        .imdb_rating_below
        .is_some_and(|r| !r.is_finite() || !(0.0..=10.0).contains(&r))
    {
        return Err(CoreError::validation(
            "imdb_rating_below must be between 0.0 and 10.0",
            Some("conditions.imdb_rating_below"),
        ));
    }
    Ok(name)
}

async fn validate_and_dedup_rule_refs_tx(
    tx: &DatabaseTransaction,
    rule: &mut RetentionRuleSpec,
) -> Result<(), CoreError> {
    use std::collections::BTreeSet;

    let lib_ids: Vec<i64> = rule
        .scope
        .library_ids
        .iter()
        .map(|id| id.as_i64())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if !lib_ids.is_empty() {
        let found = libraries::Entity::find()
            .filter(libraries::Column::Id.is_in(lib_ids.clone()))
            .all(tx)
            .await?;
        if found.len() != lib_ids.len() {
            return Err(CoreError::validation(
                "One or more scope.library_ids do not exist",
                Some("scope.library_ids"),
            ));
        }
    }
    rule.scope.library_ids = lib_ids
        .into_iter()
        .map(marquee_domain::LibraryId::new)
        .collect();

    if let Some(lid) = rule.action_config.ensure_sibling_library_id
        && libraries::Entity::find_by_id(lid.as_i64())
            .one(tx)
            .await?
            .is_none()
    {
        return Err(CoreError::validation(
            "action_config.ensure_sibling_library_id does not exist",
            Some("action_config.ensure_sibling_library_id"),
        ));
    }

    let prof_ids: Vec<i64> = rule
        .scope
        .quality_profile_ids
        .iter()
        .map(|id| id.as_i64())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if !prof_ids.is_empty() {
        let found = quality_profiles::Entity::find()
            .filter(quality_profiles::Column::Id.is_in(prof_ids.clone()))
            .all(tx)
            .await?;
        if found.len() != prof_ids.len() {
            return Err(CoreError::validation(
                "One or more scope.quality_profile_ids do not exist",
                Some("scope.quality_profile_ids"),
            ));
        }
    }
    rule.scope.quality_profile_ids = prof_ids
        .into_iter()
        .map(marquee_domain::QualityProfileId::new)
        .collect();

    if let Some(pid) = rule.action_config.ensure_sibling_profile_id
        && quality_profiles::Entity::find_by_id(pid.as_i64())
            .one(tx)
            .await?
            .is_none()
    {
        return Err(CoreError::validation(
            "action_config.ensure_sibling_profile_id does not exist",
            Some("action_config.ensure_sibling_profile_id"),
        ));
    }

    let inc_tags: Vec<i64> = rule
        .scope
        .include_tag_ids
        .iter()
        .map(|id| id.as_i64())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let exc_tags: Vec<i64> = rule
        .scope
        .exclude_tag_ids
        .iter()
        .map(|id| id.as_i64())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let all_tags: Vec<i64> = inc_tags
        .iter()
        .chain(exc_tags.iter())
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if !all_tags.is_empty() {
        let found = tags::Entity::find()
            .filter(tags::Column::Id.is_in(all_tags.clone()))
            .all(tx)
            .await?;
        if found.len() != all_tags.len() {
            return Err(CoreError::validation(
                "One or more scope tag IDs do not exist",
                Some("scope"),
            ));
        }
    }
    rule.scope.include_tag_ids = inc_tags.into_iter().map(marquee_domain::TagId::new).collect();
    rule.scope.exclude_tag_ids = exc_tags.into_iter().map(marquee_domain::TagId::new).collect();
    Ok(())
}

fn ensure_rule_manage_perms(live: &AuthPrincipal) -> Result<(), CoreError> {
    if !live.has_permission("system.settings") || !live.has_permission("library.delete") {
        return Err(CoreError::Forbidden(
            "Managing retention rules requires system.settings and library.delete".into(),
        ));
    }
    Ok(())
}

impl RetentionService {
    /// Lists all configured retention rules ordered by priority. Strictly `ReadDb`.
    pub async fn list_rules(&self) -> Result<Vec<RetentionRuleView>, CoreError> {
        let rows = retention_rules::Entity::find()
            .order_by_asc(retention_rules::Column::Priority)
            .order_by_asc(retention_rules::Column::Id)
            .all(self.db.read().conn())
            .await?;
        Ok(rows.into_iter().map(model_to_view).collect())
    }

    /// Loads a single retention rule by ID. Strictly `ReadDb`.
    pub async fn get_rule(&self, id: i64) -> Result<RetentionRuleView, CoreError> {
        let row = retention_rules::Entity::find_by_id(id)
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Retention rule {id} not found")))?;
        Ok(model_to_view(row))
    }

    /// Creates a new retention rule after verifying live `system.settings` + `library.delete`.
    pub async fn create_rule(
        &self,
        actor: &AuthPrincipal,
        input: SaveRetentionRuleInput,
    ) -> Result<RetentionRuleView, CoreError> {
        let name = validate_input(&input)?;
        let conditions_json = serde_json::to_string(&input.rule.conditions)
            .map_err(|e| CoreError::Internal(anyhow::anyhow!(e)))?;
        let now = Utc::now().fixed_offset();

        let saved = self
            .db
            .write_tx_retry(|tx| {
                let actor = actor.clone();
                let name = name.clone();
                let conditions_json = conditions_json.clone();
                let r = input.rule.clone();
                Box::pin(async move {
                    let live = IamService::resolve_live_principal_tx(tx, &actor).await?;
                    ensure_rule_manage_perms(&live)?;
                    let mut r = r;
                    validate_and_dedup_rule_refs_tx(tx, &mut r).await?;
                    let scope_json = serde_json::to_string(&r.scope)
                        .map_err(|e| CoreError::Internal(anyhow::anyhow!(e)))?;
                    let action_config_json = serde_json::to_string(&r.action_config)
                        .map_err(|e| CoreError::Internal(anyhow::anyhow!(e)))?;
                    let model = retention_rules::ActiveModel {
                        name: Set(name),
                        enabled: Set(input.enabled),
                        dry_run: Set(input.dry_run),
                        priority: Set(input.priority),
                        trigger_mode: Set(r.trigger_mode.as_str().to_string()),
                        trigger_free_gb: Set(r.trigger_free_gb),
                        target_free_gb: Set(r.target_free_gb),
                        grace_days: Set(r.grace_days),
                        scope_json: Set(scope_json),
                        conditions_json: Set(conditions_json),
                        action_kind: Set(r.action_kind.as_str().to_string()),
                        keep_unmonitored_target: Set(r.keep_unmonitored_target),
                        action_config_json: Set(action_config_json),
                        add_import_exclusion: Set(r.add_import_exclusion),
                        respect_active_seeding: Set(r.respect_active_seeding),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict("A retention rule with this name already exists".into())
                        } else {
                            CoreError::from(e)
                        }
                    })?;
                    Ok::<_, CoreError>(model)
                })
            })
            .await?;
        Ok(model_to_view(saved))
    }

    /// Updates an existing retention rule after verifying live `system.settings` + `library.delete`.
    pub async fn update_rule(
        &self,
        actor: &AuthPrincipal,
        id: i64,
        input: SaveRetentionRuleInput,
    ) -> Result<RetentionRuleView, CoreError> {
        let name = validate_input(&input)?;
        let conditions_json = serde_json::to_string(&input.rule.conditions)
            .map_err(|e| CoreError::Internal(anyhow::anyhow!(e)))?;
        let now = Utc::now().fixed_offset();

        let saved = self
            .db
            .write_tx_retry(|tx| {
                let actor = actor.clone();
                let name = name.clone();
                let conditions_json = conditions_json.clone();
                let r = input.rule.clone();
                Box::pin(async move {
                    let live = IamService::resolve_live_principal_tx(tx, &actor).await?;
                    ensure_rule_manage_perms(&live)?;
                    let mut r = r;
                    validate_and_dedup_rule_refs_tx(tx, &mut r).await?;
                    let scope_json = serde_json::to_string(&r.scope)
                        .map_err(|e| CoreError::Internal(anyhow::anyhow!(e)))?;
                    let action_config_json = serde_json::to_string(&r.action_config)
                        .map_err(|e| CoreError::Internal(anyhow::anyhow!(e)))?;
                    let row = retention_rules::Entity::find_by_id(id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Retention rule {id} not found"))
                        })?;
                    let mut am: retention_rules::ActiveModel = row.into();
                    am.name = Set(name);
                    am.enabled = Set(input.enabled);
                    am.dry_run = Set(input.dry_run);
                    am.priority = Set(input.priority);
                    am.trigger_mode = Set(r.trigger_mode.as_str().to_string());
                    am.trigger_free_gb = Set(r.trigger_free_gb);
                    am.target_free_gb = Set(r.target_free_gb);
                    am.grace_days = Set(r.grace_days);
                    am.scope_json = Set(scope_json);
                    am.conditions_json = Set(conditions_json);
                    am.action_kind = Set(r.action_kind.as_str().to_string());
                    am.keep_unmonitored_target = Set(r.keep_unmonitored_target);
                    am.action_config_json = Set(action_config_json);
                    am.add_import_exclusion = Set(r.add_import_exclusion);
                    am.respect_active_seeding = Set(r.respect_active_seeding);
                    am.updated_at = Set(now);
                    let updated = am.update(tx).await.map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict("A retention rule with this name already exists".into())
                        } else {
                            CoreError::from(e)
                        }
                    })?;
                    Ok::<_, CoreError>(updated)
                })
            })
            .await?;
        Ok(model_to_view(saved))
    }

    /// Deletes a retention rule after verifying live `system.settings` + `library.delete`.
    pub async fn delete_rule(&self, actor: &AuthPrincipal, id: i64) -> Result<(), CoreError> {
        self.db
            .write_tx_retry(|tx| {
                let actor = actor.clone();
                Box::pin(async move {
                    let live = IamService::resolve_live_principal_tx(tx, &actor).await?;
                    ensure_rule_manage_perms(&live)?;
                    let res = retention_rules::Entity::delete_by_id(id).exec(tx).await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Retention rule {id} not found"
                        )));
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await
    }
}
