//! Routing rule CRUD, priority ordering, version settings persistence, and tag-delete cleanup.
//!
//! Owns `RoutingService` rule queries/mutations and `disable_emptied_routing_rules_tx`.
//! Does *not* own validation/hydration (`routing::validation`) or evaluation (`routing::evaluate`).
//! Invariants: acquires `routing_rules:order` PG advisory lock on create/reorder and row locks
//! rules on update/disable; batches emptied-rule checks to avoid N+1 writes.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::str::FromStr;

use chrono::Utc;
use marquee_db::{
    PgLockExt, acquire_tx_advisory_locks,
    entities::{
        library_routing_rule_genres, library_routing_rule_profiles, library_routing_rule_tags,
        library_routing_rules, version_targets,
    },
};
use marquee_domain::{
    HdrMatchMode, LibraryId, MediaType, QualityProfileId, RootFolderId, RoutingConditions,
    RoutingRuleId,
};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};

use super::types::{
    CreateRoutingRuleInput, RoutingRuleView, UpdateRoutingRuleInput, VersionsSettings,
};
use super::validation::{
    MAX_RULE_PRIORITY, hydrate_rules, normalize_and_validate_conditions, parse_scalar_conditions,
    replace_rule_joins_tx, serialize_scalar_conditions, validate_optional_label,
    validate_rule_name, validate_rule_priority, validate_rule_references_tx,
};
use super::{CONFIG_KEY_VERSIONS_SETTINGS, ROUTING_BATCH_CHUNK_SIZE, RoutingService};
use crate::error::{CoreError, is_foreign_key_violation, is_unique_violation};

const ROUTING_ORDER_LOCK: &str = "routing_rules:order";

impl RoutingService {
    pub async fn get_settings(&self) -> Result<VersionsSettings, CoreError> {
        Ok(self
            .config_store
            .get_json::<VersionsSettings>(CONFIG_KEY_VERSIONS_SETTINGS)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default())
    }

    pub async fn update_settings(
        &self,
        settings: VersionsSettings,
    ) -> Result<VersionsSettings, CoreError> {
        self.config_store
            .set_json(CONFIG_KEY_VERSIONS_SETTINGS, &settings, 1)
            .await?;
        Ok(settings)
    }

    pub async fn list_rules(&self) -> Result<Vec<RoutingRuleView>, CoreError> {
        let conn = self.db.read().conn();
        let rows = library_routing_rules::Entity::find()
            .order_by_asc(library_routing_rules::Column::Priority)
            .order_by_asc(library_routing_rules::Column::Id)
            .all(conn)
            .await?;
        hydrate_rules(conn, rows).await
    }

    pub async fn get_rule(&self, id: RoutingRuleId) -> Result<RoutingRuleView, CoreError> {
        let conn = self.db.read().conn();
        let row = library_routing_rules::Entity::find_by_id(id.as_i64())
            .one(conn)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Routing rule {} not found", id.as_i64()))
            })?;
        let mut hydrated = hydrate_rules(conn, vec![row]).await?;
        hydrated.pop().ok_or_else(|| {
            CoreError::NotFound(format!("Routing rule {} not found", id.as_i64()))
        })
    }

    pub async fn create_rule(
        &self,
        input: CreateRoutingRuleInput,
    ) -> Result<RoutingRuleView, CoreError> {
        let clean_name = validate_rule_name(&input.name)?;
        let clean_label = validate_optional_label(input.default_label.as_deref())?;
        let clean_conditions = normalize_and_validate_conditions(input.conditions)?;
        let explicit_priority = input.priority.map(validate_rule_priority).transpose()?;
        let scalar_json = serialize_scalar_conditions(&clean_conditions)?;

        let now = Utc::now().fixed_offset();
        let inserted_id = self
            .db
            .write_tx_retry(|tx| {
                let name = clean_name.clone();
                let default_label = clean_label.clone();
                let conditions = clean_conditions.clone();
                let conditions_json = scalar_json.clone();
                Box::pin(async move {
                    if explicit_priority.is_none() {
                        acquire_tx_advisory_locks(tx, &[ROUTING_ORDER_LOCK]).await?;
                    }
                    validate_rule_references_tx(
                        tx,
                        input.media_type,
                        input.target_library_id,
                        input.target_root_folder_id,
                        &conditions,
                    )
                    .await?;

                    let priority = match explicit_priority {
                        Some(p) => p,
                        None => library_routing_rules::Entity::find()
                            .order_by_desc(library_routing_rules::Column::Priority)
                            .one(tx)
                            .await?
                            .map(|r| r.priority.saturating_add(10).min(MAX_RULE_PRIORITY))
                            .unwrap_or(10),
                    };

                    let row = library_routing_rules::ActiveModel {
                        name: Set(name.clone()),
                        priority: Set(priority),
                        enabled: Set(input.enabled),
                        media_type: Set(input.media_type.as_str().to_string()),
                        target_library_id: Set(input.target_library_id.as_i64()),
                        target_root_folder_id: Set(input.target_root_folder_id.as_i64()),
                        default_label: Set(default_label),
                        conditions_json: Set(conditions_json),
                        relocate_on_import: Set(input.relocate_on_import),
                        auto_move_on_retag: Set(input.auto_move_on_retag),
                        import_conflict_policy: Set(input
                            .import_conflict_policy
                            .as_str()
                            .to_string()),
                        apply_to_unified_arr: Set(input.apply_to_unified_arr),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| map_rule_write_err(e, &name))?;

                    replace_rule_joins_tx(tx, row.id, &conditions).await?;
                    Ok::<_, CoreError>(RoutingRuleId::new(row.id))
                })
            })
            .await?;

        self.get_rule(inserted_id).await
    }

    pub async fn update_rule(
        &self,
        id: RoutingRuleId,
        input: UpdateRoutingRuleInput,
    ) -> Result<RoutingRuleView, CoreError> {
        let clean_name = input
            .name
            .as_deref()
            .map(validate_rule_name)
            .transpose()?;
        let clean_label = match input.default_label {
            Some(opt) => Some(validate_optional_label(opt.as_deref())?),
            None => None,
        };
        let explicit_priority = input.priority.map(validate_rule_priority).transpose()?;
        let clean_conditions = input
            .conditions
            .map(normalize_and_validate_conditions)
            .transpose()?;
        let scalar_json = clean_conditions
            .as_ref()
            .map(serialize_scalar_conditions)
            .transpose()?;

        let now = Utc::now().fixed_offset();
        self.db
            .write_tx_retry(|tx| {
                let name = clean_name.clone();
                let default_label = clean_label.clone();
                let conditions = clean_conditions.clone();
                let conditions_json = scalar_json.clone();
                Box::pin(async move {
                    let Some(existing_peek) =
                        library_routing_rules::Entity::find_by_id(id.as_i64())
                            .one(tx)
                            .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Routing rule {} not found",
                            id.as_i64()
                        )));
                    };

                    let effective_media_type = match input.media_type {
                        Some(mt) => mt,
                        None => MediaType::from_str(&existing_peek.media_type)
                            .unwrap_or(MediaType::Movie),
                    };
                    let effective_lib_id = input
                        .target_library_id
                        .unwrap_or_else(|| LibraryId::new(existing_peek.target_library_id));
                    let effective_rf_id = input
                        .target_root_folder_id
                        .unwrap_or_else(|| RootFolderId::new(existing_peek.target_root_folder_id));

                    let stored_cond = if conditions.is_none()
                        && (input.enabled == Some(true) || input.media_type.is_some())
                    {
                        let hydrated = hydrate_existing_conditions_tx(tx, &existing_peek).await?;
                        if input.enabled == Some(true) && hydrated.is_empty() {
                            return Err(CoreError::validation(
                                "Cannot enable a routing rule with no remaining conditions",
                                Some("enabled"),
                            ));
                        }
                        Some(hydrated)
                    } else {
                        None
                    };
                    let ref_conditions = if let Some(ref c) = conditions {
                        c
                    } else if let Some(ref sc) = stored_cond {
                        sc
                    } else {
                        &RoutingConditions::default()
                    };

                    // Canonical PG lock order: lock referenced libraries / root_folders / tags /
                    // quality_profiles BEFORE taking FOR UPDATE on `library_routing_rules`.
                    validate_rule_references_tx(
                        tx,
                        effective_media_type,
                        effective_lib_id,
                        effective_rf_id,
                        ref_conditions,
                    )
                    .await?;

                    let Some(existing) = library_routing_rules::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Routing rule {} not found",
                            id.as_i64()
                        )));
                    };
                    if existing.media_type != existing_peek.media_type
                        || existing.target_library_id != existing_peek.target_library_id
                        || existing.target_root_folder_id != existing_peek.target_root_folder_id
                    {
                        return Err(CoreError::Conflict(
                            "Routing rule target changed concurrently; retry".to_string(),
                        ));
                    }
                    if let Some(ref sc) = stored_cond {
                        let live_cond = hydrate_existing_conditions_tx(tx, &existing).await?;
                        if existing.conditions_json != existing_peek.conditions_json
                            || &live_cond != sc
                        {
                            return Err(CoreError::Conflict(
                                "Routing rule conditions changed concurrently; retry".to_string(),
                            ));
                        }
                        if input.enabled == Some(true) && live_cond.is_empty() {
                            return Err(CoreError::validation(
                                "Cannot enable a routing rule with no remaining conditions",
                                Some("enabled"),
                            ));
                        }
                    }

                    let err_name = name.clone().unwrap_or_else(|| existing.name.clone());
                    let mut active: library_routing_rules::ActiveModel = existing.into();
                    if let Some(n) = name {
                        active.name = Set(n);
                    }
                    if let Some(p) = explicit_priority {
                        active.priority = Set(p);
                    }
                    if let Some(en) = input.enabled {
                        active.enabled = Set(en);
                    }
                    if let Some(mt) = input.media_type {
                        active.media_type = Set(mt.as_str().to_string());
                    }
                    if let Some(lid) = input.target_library_id {
                        active.target_library_id = Set(lid.as_i64());
                    }
                    if let Some(rfid) = input.target_root_folder_id {
                        active.target_root_folder_id = Set(rfid.as_i64());
                    }
                    if let Some(lbl) = default_label {
                        active.default_label = Set(lbl);
                    }
                    if let Some(cj) = conditions_json {
                        active.conditions_json = Set(cj);
                    }
                    if let Some(rel) = input.relocate_on_import {
                        active.relocate_on_import = Set(rel);
                    }
                    if let Some(retag) = input.auto_move_on_retag {
                        active.auto_move_on_retag = Set(retag);
                    }
                    if let Some(pol) = input.import_conflict_policy {
                        active.import_conflict_policy = Set(pol.as_str().to_string());
                    }
                    if let Some(arr) = input.apply_to_unified_arr {
                        active.apply_to_unified_arr = Set(arr);
                    }
                    active.updated_at = Set(now);

                    active
                        .update(tx)
                        .await
                        .map_err(|e| map_rule_write_err(e, &err_name))?;

                    if let Some(ref cond) = conditions {
                        replace_rule_joins_tx(tx, id.as_i64(), cond).await?;
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        self.get_rule(id).await
    }

    pub async fn delete_rule(&self, id: RoutingRuleId) -> Result<(), CoreError> {
        self.db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    let Some(_existing) = library_routing_rules::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Routing rule {} not found",
                            id.as_i64()
                        )));
                    };
                    // Lock referencing `version_targets` in ascending PK order and detach them
                    // explicitly before deleting the rule (avoids unordered PG ON DELETE SET NULL
                    // RI trigger deadlocks against concurrent moves/bulk edits).
                    let target_ids: Vec<i64> = version_targets::Entity::find()
                        .select_only()
                        .column(version_targets::Column::Id)
                        .filter(version_targets::Column::RoutedByRuleId.eq(id.as_i64()))
                        .order_by_asc(version_targets::Column::Id)
                        .lock_exclusive_pg(tx)
                        .into_tuple::<i64>()
                        .all(tx)
                        .await?;
                    for chunk in target_ids.chunks(ROUTING_BATCH_CHUNK_SIZE) {
                        version_targets::Entity::update_many()
                            .col_expr(
                                version_targets::Column::RoutedByRuleId,
                                Expr::value(Option::<i64>::None),
                            )
                            .filter(version_targets::Column::Id.is_in(chunk.to_vec()))
                            .exec(tx)
                            .await?;
                    }
                    let res = library_routing_rules::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Routing rule {} not found",
                            id.as_i64()
                        )));
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await
    }

    pub async fn reorder_rules(
        &self,
        ordered_ids: Vec<RoutingRuleId>,
    ) -> Result<Vec<RoutingRuleView>, CoreError> {
        if ordered_ids.is_empty() {
            return Err(CoreError::validation(
                "rule_ids must contain at least one routing rule ID",
                Some("rule_ids"),
            ));
        }
        let mut unique_check = BTreeSet::new();
        for rid in &ordered_ids {
            let raw = rid.as_i64();
            if raw <= 0 {
                return Err(CoreError::validation(
                    "rule_ids must contain only positive integers",
                    Some("rule_ids"),
                ));
            }
            if !unique_check.insert(raw) {
                return Err(CoreError::validation(
                    format!("Duplicate routing rule ID {raw} in rule_ids"),
                    Some("rule_ids"),
                ));
            }
        }
        let now = Utc::now().fixed_offset();
        self.db
            .write_tx_retry(|tx| {
                let ordered_ids = ordered_ids.clone();
                Box::pin(async move {
                    acquire_tx_advisory_locks(tx, &[ROUTING_ORDER_LOCK]).await?;
                    let existing = library_routing_rules::Entity::find()
                        .order_by_asc(library_routing_rules::Column::Id)
                        .lock_exclusive_pg(tx)
                        .all(tx)
                        .await?;
                    let existing_map: HashMap<i64, library_routing_rules::Model> =
                        existing.into_iter().map(|r| (r.id, r)).collect();

                    let mut seen = BTreeSet::new();
                    let mut next_priority: i32 = 10;
                    for rid in ordered_ids {
                        let raw = rid.as_i64();
                        seen.insert(raw);
                        let Some(row) = existing_map.get(&raw).cloned() else {
                            return Err(CoreError::NotFound(format!(
                                "Routing rule {raw} not found"
                            )));
                        };
                        let clamped = next_priority.min(MAX_RULE_PRIORITY);
                        if row.priority != clamped {
                            let mut active: library_routing_rules::ActiveModel = row.into();
                            active.priority = Set(clamped);
                            active.updated_at = Set(now);
                            active.update(tx).await?;
                        }
                        next_priority = next_priority.saturating_add(10).min(MAX_RULE_PRIORITY);
                    }

                    let mut remaining: Vec<library_routing_rules::Model> = existing_map
                        .into_values()
                        .filter(|r| !seen.contains(&r.id))
                        .collect();
                    remaining.sort_by_key(|r| (r.priority, r.id));
                    for row in remaining {
                        let clamped = next_priority.min(MAX_RULE_PRIORITY);
                        if row.priority != clamped {
                            let mut active: library_routing_rules::ActiveModel = row.into();
                            active.priority = Set(clamped);
                            active.updated_at = Set(now);
                            active.update(tx).await?;
                        }
                        next_priority = next_priority.saturating_add(10).min(MAX_RULE_PRIORITY);
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        self.list_rules().await
    }
}

fn map_rule_write_err(e: sea_orm::DbErr, name: &str) -> CoreError {
    if is_unique_violation(&e) {
        CoreError::Conflict(format!("Routing rule '{name}' already exists"))
    } else if is_foreign_key_violation(&e) {
        CoreError::Conflict(
            "Referenced library, root folder, tag, genre, or quality profile was removed concurrently"
                .to_string(),
        )
    } else {
        CoreError::from(e)
    }
}

async fn hydrate_existing_conditions_tx<C: ConnectionTrait>(
    tx: &C,
    existing: &library_routing_rules::Model,
) -> Result<RoutingConditions, CoreError> {
    let scalar = parse_scalar_conditions(existing.id, &existing.conditions_json);
    let tag_ids = library_routing_rule_tags::Entity::find()
        .select_only()
        .column(library_routing_rule_tags::Column::TagId)
        .filter(library_routing_rule_tags::Column::RuleId.eq(existing.id))
        .order_by_asc(library_routing_rule_tags::Column::TagId)
        .into_tuple::<i64>()
        .all(tx)
        .await?
        .into_iter()
        .map(marquee_domain::TagId::new)
        .collect();
    let genre_ids = library_routing_rule_genres::Entity::find()
        .select_only()
        .column(library_routing_rule_genres::Column::GenreId)
        .filter(library_routing_rule_genres::Column::RuleId.eq(existing.id))
        .order_by_asc(library_routing_rule_genres::Column::GenreId)
        .into_tuple::<i64>()
        .all(tx)
        .await?
        .into_iter()
        .map(marquee_domain::GenreId::new)
        .collect();
    let quality_profile_ids = library_routing_rule_profiles::Entity::find()
        .select_only()
        .column(library_routing_rule_profiles::Column::QualityProfileId)
        .filter(library_routing_rule_profiles::Column::RuleId.eq(existing.id))
        .order_by_asc(library_routing_rule_profiles::Column::QualityProfileId)
        .into_tuple::<i64>()
        .all(tx)
        .await?
        .into_iter()
        .map(QualityProfileId::new)
        .collect();

    Ok(RoutingConditions {
        tag_ids,
        genre_ids,
        quality_profile_ids,
        resolutions: scalar.resolutions,
        hdr_mode: scalar.hdr_mode,
        hdr_formats: scalar.hdr_formats,
        content_ratings: scalar.content_ratings,
        original_languages: scalar.original_languages,
        edition_regex: scalar.edition_regex,
    })
}

/// Auto-disable any enabled routing rules in `candidate_rule_ids` whose remaining conditions
/// became empty after a referenced tag, genre, or quality profile was deleted via CASCADE.
pub(crate) async fn disable_emptied_routing_rules_tx(
    tx: &sea_orm::DatabaseTransaction,
    candidate_rule_ids: &[i64],
) -> Result<(), CoreError> {
    let unique_ids: Vec<i64> = candidate_rule_ids
        .iter()
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if unique_ids.is_empty() {
        return Ok(());
    }

    let now = Utc::now().fixed_offset();
    for chunk in unique_ids.chunks(ROUTING_BATCH_CHUNK_SIZE) {
        let enabled_rules = library_routing_rules::Entity::find()
            .filter(library_routing_rules::Column::Id.is_in(chunk.to_vec()))
            .filter(library_routing_rules::Column::Enabled.eq(true))
            .order_by_asc(library_routing_rules::Column::Id)
            .lock_exclusive_pg(tx)
            .all(tx)
            .await?;

        let no_scalar_ids: Vec<i64> = enabled_rules
            .into_iter()
            .filter(|rule| {
                let scalar = parse_scalar_conditions(rule.id, &rule.conditions_json);
                scalar.resolutions.is_empty()
                    && scalar.hdr_mode == HdrMatchMode::Any
                    && scalar.hdr_formats.is_empty()
                    && scalar.content_ratings.is_empty()
                    && scalar.original_languages.is_empty()
                    && scalar
                        .edition_regex
                        .as_deref()
                        .map(str::trim)
                        .is_none_or(str::is_empty)
            })
            .map(|r| r.id)
            .collect();
        if no_scalar_ids.is_empty() {
            continue;
        }

        let mut non_empty: HashSet<i64> = HashSet::new();
        for rid in library_routing_rule_tags::Entity::find()
            .select_only()
            .column(library_routing_rule_tags::Column::RuleId)
            .distinct()
            .filter(library_routing_rule_tags::Column::RuleId.is_in(no_scalar_ids.clone()))
            .into_tuple::<i64>()
            .all(tx)
            .await?
        {
            non_empty.insert(rid);
        }
        for rid in library_routing_rule_genres::Entity::find()
            .select_only()
            .column(library_routing_rule_genres::Column::RuleId)
            .distinct()
            .filter(library_routing_rule_genres::Column::RuleId.is_in(no_scalar_ids.clone()))
            .into_tuple::<i64>()
            .all(tx)
            .await?
        {
            non_empty.insert(rid);
        }
        for rid in library_routing_rule_profiles::Entity::find()
            .select_only()
            .column(library_routing_rule_profiles::Column::RuleId)
            .distinct()
            .filter(library_routing_rule_profiles::Column::RuleId.is_in(no_scalar_ids.clone()))
            .into_tuple::<i64>()
            .all(tx)
            .await?
        {
            non_empty.insert(rid);
        }

        let to_disable: Vec<i64> = no_scalar_ids
            .into_iter()
            .filter(|id| !non_empty.contains(id))
            .collect();
        if !to_disable.is_empty() {
            library_routing_rules::Entity::update_many()
                .col_expr(library_routing_rules::Column::Enabled, Expr::value(false))
                .col_expr(library_routing_rules::Column::UpdatedAt, Expr::value(now))
                .filter(library_routing_rules::Column::Id.is_in(to_disable))
                .exec(tx)
                .await?;
        }
    }

    Ok(())
}
