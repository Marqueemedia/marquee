//! Routing rule CRUD, priority ordering, version settings persistence, and tag-delete cleanup.
//!
//! Owns `RoutingService` rule queries/mutations (`list_rules`, `get_rule`, `create_rule`,
//! `update_rule`, `delete_rule`, `reorder_rules`), `versions.settings`, and
//! `disable_emptied_routing_rules_tx`. Does *not* own rule evaluation (`routing::evaluate`).
//! Invariants: rule writes validate library/root-folder/tag/genre/profile references inside
//! `write_tx` and auto-disable rules left with zero conditions when tags are deleted.

use std::collections::{BTreeSet, HashMap};
use std::str::FromStr;

use chrono::Utc;
use marquee_db::entities::{
    genres, libraries, library_routing_rule_genres, library_routing_rule_profiles,
    library_routing_rule_tags, library_routing_rules, quality_profiles, root_folders, tags,
};
use marquee_domain::{
    GenreId, HdrMatchMode, ImportConflictPolicy, LibraryId, MediaType, QualityProfileId,
    RootFolderId, RoutingConditions, RoutingRuleId, TagId, compile_edition_regex,
    normalize_resolution_token,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, Set,
};

use super::types::{
    CreateRoutingRuleInput, RoutingRuleView, ScalarConditionsJson, UpdateRoutingRuleInput,
    VersionsSettings,
};
use super::{CONFIG_KEY_VERSIONS_SETTINGS, ROUTING_BATCH_CHUNK_SIZE, RoutingService};
use crate::error::{CoreError, is_unique_violation};

const MAX_RULE_NAME_CHARS: usize = 128;
const MAX_DEFAULT_LABEL_CHARS: usize = 64;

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
        let scalar_json = serialize_scalar_conditions(&clean_conditions)?;

        let now = Utc::now().fixed_offset();
        let inserted_id = self
            .db
            .write_tx(|tx| {
                let name = clean_name.clone();
                let default_label = clean_label.clone();
                let conditions = clean_conditions.clone();
                let conditions_json = scalar_json.clone();
                Box::pin(async move {
                    validate_rule_references_tx(
                        tx,
                        input.media_type,
                        input.target_library_id,
                        input.target_root_folder_id,
                        &conditions,
                    )
                    .await?;

                    // Place auto-assigned priorities strictly after the current max priority
                    // so deletions do not create duplicate priority values.
                    let priority = match input.priority {
                        Some(p) => p,
                        None => library_routing_rules::Entity::find()
                            .order_by_desc(library_routing_rules::Column::Priority)
                            .one(tx)
                            .await?
                            .map(|r| r.priority.saturating_add(10))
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
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(format!("Routing rule '{name}' already exists"))
                        } else {
                            CoreError::from(e)
                        }
                    })?;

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
            .write_tx(|tx| {
                let name = clean_name.clone();
                let default_label = clean_label.clone();
                let conditions = clean_conditions.clone();
                let conditions_json = scalar_json.clone();
                Box::pin(async move {
                    let Some(existing) =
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
                        None => MediaType::from_str(&existing.media_type)
                            .unwrap_or(MediaType::Movie),
                    };
                    let effective_lib_id = input
                        .target_library_id
                        .unwrap_or_else(|| LibraryId::new(existing.target_library_id));
                    let effective_rf_id = input
                        .target_root_folder_id
                        .unwrap_or_else(|| RootFolderId::new(existing.target_root_folder_id));

                    let empty_cond = RoutingConditions::default();
                    validate_rule_references_tx(
                        tx,
                        effective_media_type,
                        effective_lib_id,
                        effective_rf_id,
                        conditions.as_ref().unwrap_or(&empty_cond),
                    )
                    .await?;

                    let err_name = name.clone().unwrap_or_else(|| existing.name.clone());
                    let mut active: library_routing_rules::ActiveModel = existing.into();
                    if let Some(n) = name {
                        active.name = Set(n);
                    }
                    if let Some(p) = input.priority {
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

                    active.update(tx).await.map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(format!("Routing rule '{err_name}' already exists"))
                        } else {
                            CoreError::from(e)
                        }
                    })?;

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
            .write_tx(|tx| {
                Box::pin(async move {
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
        let now = Utc::now().fixed_offset();
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let existing = library_routing_rules::Entity::find().all(tx).await?;
                    let existing_map: HashMap<i64, library_routing_rules::Model> =
                        existing.into_iter().map(|r| (r.id, r)).collect();

                    let mut seen = BTreeSet::new();
                    let mut next_priority: i32 = 10;
                    for rid in ordered_ids {
                        let raw = rid.as_i64();
                        if !seen.insert(raw) {
                            continue;
                        }
                        let Some(row) = existing_map.get(&raw).cloned() else {
                            return Err(CoreError::NotFound(format!(
                                "Routing rule {raw} not found"
                            )));
                        };
                        if row.priority != next_priority {
                            let mut active: library_routing_rules::ActiveModel = row.into();
                            active.priority = Set(next_priority);
                            active.updated_at = Set(now);
                            active.update(tx).await?;
                        }
                        next_priority = next_priority.saturating_add(10);
                    }

                    // Push any rules omitted from the list after the explicitly ordered ones.
                    let mut remaining: Vec<library_routing_rules::Model> = existing_map
                        .into_values()
                        .filter(|r| !seen.contains(&r.id))
                        .collect();
                    remaining.sort_by_key(|r| (r.priority, r.id));
                    for row in remaining {
                        if row.priority != next_priority {
                            let mut active: library_routing_rules::ActiveModel = row.into();
                            active.priority = Set(next_priority);
                            active.updated_at = Set(now);
                            active.update(tx).await?;
                        }
                        next_priority = next_priority.saturating_add(10);
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        self.list_rules().await
    }
}

fn validate_rule_name(raw: &str) -> Result<String, CoreError> {
    if raw.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Routing rule name cannot contain control characters",
            Some("name"),
        ));
    }
    let trimmed = raw.trim();
    let count = trimmed.chars().count();
    if count == 0 || count > MAX_RULE_NAME_CHARS {
        return Err(CoreError::validation(
            "Routing rule name must be 1..128 characters",
            Some("name"),
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_optional_label(raw: Option<&str>) -> Result<Option<String>, CoreError> {
    let Some(raw_str) = raw else {
        return Ok(None);
    };
    if raw_str.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Default label cannot contain control characters",
            Some("default_label"),
        ));
    }
    let trimmed = raw_str.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > MAX_DEFAULT_LABEL_CHARS {
        return Err(CoreError::validation(
            "Default label must be at most 64 characters",
            Some("default_label"),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

fn dedup_strings_ci(items: Vec<String>, lowercase: bool) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(items.len());
    for raw in items {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
            continue;
        }
        let val = if lowercase {
            trimmed.to_ascii_lowercase()
        } else {
            trimmed.to_string()
        };
        if seen.insert(val.to_ascii_lowercase()) {
            out.push(val);
        }
    }
    out
}

fn normalize_and_validate_conditions(
    mut cond: RoutingConditions,
) -> Result<RoutingConditions, CoreError> {
    cond.tag_ids = dedup_preserve_order(cond.tag_ids);
    cond.genre_ids = dedup_preserve_order(cond.genre_ids);
    cond.quality_profile_ids = dedup_preserve_order(cond.quality_profile_ids);
    {
        let mut seen_res = BTreeSet::new();
        let mut norm_res = Vec::with_capacity(cond.resolutions.len());
        for raw in std::mem::take(&mut cond.resolutions) {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Some(canonical) = normalize_resolution_token(trimmed) else {
                return Err(CoreError::validation(
                    format!("Unrecognized resolution '{trimmed}' in routing rule conditions"),
                    Some("conditions.resolutions"),
                ));
            };
            if seen_res.insert(canonical) {
                norm_res.push(canonical.to_string());
            }
        }
        cond.resolutions = norm_res;
    }
    cond.hdr_formats = dedup_strings_ci(cond.hdr_formats, false);
    cond.content_ratings = dedup_strings_ci(cond.content_ratings, false);
    cond.original_languages = dedup_strings_ci(cond.original_languages, true);
    cond.edition_regex = cond
        .edition_regex
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if let Some(ref pat) = cond.edition_regex {
        compile_edition_regex(pat)
            .map_err(|msg| CoreError::validation(msg, Some("conditions.edition_regex")))?;
    }

    if cond.is_empty() {
        return Err(CoreError::validation(
            "Routing rule must specify at least one condition",
            Some("conditions"),
        ));
    }

    Ok(cond)
}

fn dedup_preserve_order<T: Ord + Copy>(items: Vec<T>) -> Vec<T> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if seen.insert(item) {
            out.push(item);
        }
    }
    out
}

fn serialize_scalar_conditions(cond: &RoutingConditions) -> Result<String, CoreError> {
    let scalar = ScalarConditionsJson {
        resolutions: cond.resolutions.clone(),
        hdr_mode: cond.hdr_mode,
        hdr_formats: cond.hdr_formats.clone(),
        content_ratings: cond.content_ratings.clone(),
        original_languages: cond.original_languages.clone(),
        edition_regex: cond.edition_regex.clone(),
    };
    serde_json::to_string(&scalar)
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("Failed to serialize conditions: {e}")))
}

async fn validate_rule_references_tx<C: ConnectionTrait>(
    tx: &C,
    media_type: MediaType,
    target_library_id: LibraryId,
    target_root_folder_id: RootFolderId,
    conditions: &RoutingConditions,
) -> Result<(), CoreError> {
    let Some(lib) = libraries::Entity::find_by_id(target_library_id.as_i64())
        .one(tx)
        .await?
    else {
        return Err(CoreError::NotFound(format!(
            "Library {} not found",
            target_library_id.as_i64()
        )));
    };
    if lib.media_type != media_type.as_str() {
        return Err(CoreError::validation(
            format!(
                "Target library '{}' has media_type '{}', which does not match rule media_type '{}'",
                lib.name,
                lib.media_type,
                media_type.as_str()
            ),
            Some("target_library_id"),
        ));
    }

    let Some(rf) = root_folders::Entity::find_by_id(target_root_folder_id.as_i64())
        .one(tx)
        .await?
    else {
        return Err(CoreError::NotFound(format!(
            "Root folder {} not found",
            target_root_folder_id.as_i64()
        )));
    };
    if rf.library_id != lib.id {
        return Err(CoreError::validation(
            "Target root folder does not belong to the target library",
            Some("target_root_folder_id"),
        ));
    }

    if !conditions.tag_ids.is_empty() {
        let raw: Vec<i64> = conditions.tag_ids.iter().map(|id| id.as_i64()).collect();
        let mut found = 0u64;
        for chunk in raw.chunks(ROUTING_BATCH_CHUNK_SIZE) {
            found += tags::Entity::find()
                .filter(tags::Column::Id.is_in(chunk.to_vec()))
                .count(tx)
                .await?;
        }
        if found as usize != raw.len() {
            return Err(CoreError::validation(
                "One or more referenced tags do not exist",
                Some("conditions.tag_ids"),
            ));
        }
    }

    if !conditions.genre_ids.is_empty() {
        let raw: Vec<i64> = conditions.genre_ids.iter().map(|id| id.as_i64()).collect();
        let mut found = 0u64;
        for chunk in raw.chunks(ROUTING_BATCH_CHUNK_SIZE) {
            found += genres::Entity::find()
                .filter(genres::Column::Id.is_in(chunk.to_vec()))
                .count(tx)
                .await?;
        }
        if found as usize != raw.len() {
            return Err(CoreError::validation(
                "One or more referenced genres do not exist",
                Some("conditions.genre_ids"),
            ));
        }
    }

    if !conditions.quality_profile_ids.is_empty() {
        let raw: Vec<i64> = conditions
            .quality_profile_ids
            .iter()
            .map(|id| id.as_i64())
            .collect();
        let mut found = 0u64;
        for chunk in raw.chunks(ROUTING_BATCH_CHUNK_SIZE) {
            found += quality_profiles::Entity::find()
                .filter(quality_profiles::Column::Id.is_in(chunk.to_vec()))
                .count(tx)
                .await?;
        }
        if found as usize != raw.len() {
            return Err(CoreError::validation(
                "One or more referenced quality profiles do not exist",
                Some("conditions.quality_profile_ids"),
            ));
        }
    }

    Ok(())
}

async fn replace_rule_joins_tx<C: ConnectionTrait>(
    tx: &C,
    rule_id: i64,
    conditions: &RoutingConditions,
) -> Result<(), CoreError> {
    library_routing_rule_tags::Entity::delete_many()
        .filter(library_routing_rule_tags::Column::RuleId.eq(rule_id))
        .exec(tx)
        .await?;
    if !conditions.tag_ids.is_empty() {
        let models: Vec<library_routing_rule_tags::ActiveModel> = conditions
            .tag_ids
            .iter()
            .map(|tid| library_routing_rule_tags::ActiveModel {
                rule_id: Set(rule_id),
                tag_id: Set(tid.as_i64()),
            })
            .collect();
        for chunk in models.chunks(ROUTING_BATCH_CHUNK_SIZE) {
            library_routing_rule_tags::Entity::insert_many(chunk.to_vec())
                .exec(tx)
                .await?;
        }
    }

    library_routing_rule_genres::Entity::delete_many()
        .filter(library_routing_rule_genres::Column::RuleId.eq(rule_id))
        .exec(tx)
        .await?;
    if !conditions.genre_ids.is_empty() {
        let models: Vec<library_routing_rule_genres::ActiveModel> = conditions
            .genre_ids
            .iter()
            .map(|gid| library_routing_rule_genres::ActiveModel {
                rule_id: Set(rule_id),
                genre_id: Set(gid.as_i64()),
            })
            .collect();
        for chunk in models.chunks(ROUTING_BATCH_CHUNK_SIZE) {
            library_routing_rule_genres::Entity::insert_many(chunk.to_vec())
                .exec(tx)
                .await?;
        }
    }

    library_routing_rule_profiles::Entity::delete_many()
        .filter(library_routing_rule_profiles::Column::RuleId.eq(rule_id))
        .exec(tx)
        .await?;
    if !conditions.quality_profile_ids.is_empty() {
        let models: Vec<library_routing_rule_profiles::ActiveModel> = conditions
            .quality_profile_ids
            .iter()
            .map(|pid| library_routing_rule_profiles::ActiveModel {
                rule_id: Set(rule_id),
                quality_profile_id: Set(pid.as_i64()),
            })
            .collect();
        for chunk in models.chunks(ROUTING_BATCH_CHUNK_SIZE) {
            library_routing_rule_profiles::Entity::insert_many(chunk.to_vec())
                .exec(tx)
                .await?;
        }
    }

    Ok(())
}

/// Auto-disable any enabled routing rules in `candidate_rule_ids` whose remaining conditions
/// became empty after a referenced tag, genre, or quality profile was deleted via CASCADE.
pub(crate) async fn disable_emptied_routing_rules_tx<C: ConnectionTrait>(
    tx: &C,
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
            .all(tx)
            .await?;

        for rule in enabled_rules {
            let scalar: ScalarConditionsJson =
                serde_json::from_str(&rule.conditions_json).unwrap_or_default();
            let has_scalar = !scalar.resolutions.is_empty()
                || scalar.hdr_mode != HdrMatchMode::Any
                || !scalar.hdr_formats.is_empty()
                || !scalar.content_ratings.is_empty()
                || !scalar.original_languages.is_empty()
                || scalar
                    .edition_regex
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|s| !s.is_empty());
            if has_scalar {
                continue;
            }

            let tag_cnt = library_routing_rule_tags::Entity::find()
                .filter(library_routing_rule_tags::Column::RuleId.eq(rule.id))
                .count(tx)
                .await?;
            if tag_cnt > 0 {
                continue;
            }
            let genre_cnt = library_routing_rule_genres::Entity::find()
                .filter(library_routing_rule_genres::Column::RuleId.eq(rule.id))
                .count(tx)
                .await?;
            if genre_cnt > 0 {
                continue;
            }
            let prof_cnt = library_routing_rule_profiles::Entity::find()
                .filter(library_routing_rule_profiles::Column::RuleId.eq(rule.id))
                .count(tx)
                .await?;
            if prof_cnt > 0 {
                continue;
            }

            let mut active: library_routing_rules::ActiveModel = rule.into();
            active.enabled = Set(false);
            active.updated_at = Set(now);
            active.update(tx).await?;
        }
    }

    Ok(())
}

async fn hydrate_rules<C: ConnectionTrait>(
    conn: &C,
    rows: Vec<library_routing_rules::Model>,
) -> Result<Vec<RoutingRuleView>, CoreError> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }

    let rule_ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let lib_ids: Vec<i64> = rows
        .iter()
        .map(|r| r.target_library_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let rf_ids: Vec<i64> = rows
        .iter()
        .map(|r| r.target_root_folder_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let mut libs: HashMap<i64, String> = HashMap::new();
    for chunk in lib_ids.chunks(ROUTING_BATCH_CHUNK_SIZE) {
        for l in libraries::Entity::find()
            .filter(libraries::Column::Id.is_in(chunk.to_vec()))
            .all(conn)
            .await?
        {
            libs.insert(l.id, l.name);
        }
    }

    let mut rfs: HashMap<i64, String> = HashMap::new();
    for chunk in rf_ids.chunks(ROUTING_BATCH_CHUNK_SIZE) {
        for rf in root_folders::Entity::find()
            .filter(root_folders::Column::Id.is_in(chunk.to_vec()))
            .all(conn)
            .await?
        {
            rfs.insert(rf.id, rf.path);
        }
    }

    let mut tags_map: HashMap<i64, Vec<TagId>> = HashMap::new();
    let mut genres_map: HashMap<i64, Vec<GenreId>> = HashMap::new();
    let mut profiles_map: HashMap<i64, Vec<QualityProfileId>> = HashMap::new();

    for chunk in rule_ids.chunks(ROUTING_BATCH_CHUNK_SIZE) {
        for j in library_routing_rule_tags::Entity::find()
            .filter(library_routing_rule_tags::Column::RuleId.is_in(chunk.to_vec()))
            .order_by_asc(library_routing_rule_tags::Column::TagId)
            .all(conn)
            .await?
        {
            tags_map
                .entry(j.rule_id)
                .or_default()
                .push(TagId::new(j.tag_id));
        }

        for j in library_routing_rule_genres::Entity::find()
            .filter(library_routing_rule_genres::Column::RuleId.is_in(chunk.to_vec()))
            .order_by_asc(library_routing_rule_genres::Column::GenreId)
            .all(conn)
            .await?
        {
            genres_map
                .entry(j.rule_id)
                .or_default()
                .push(GenreId::new(j.genre_id));
        }

        for j in library_routing_rule_profiles::Entity::find()
            .filter(library_routing_rule_profiles::Column::RuleId.is_in(chunk.to_vec()))
            .order_by_asc(library_routing_rule_profiles::Column::QualityProfileId)
            .all(conn)
            .await?
        {
            profiles_map
                .entry(j.rule_id)
                .or_default()
                .push(QualityProfileId::new(j.quality_profile_id));
        }
    }

    Ok(rows
        .into_iter()
        .map(|r| {
            let scalar: ScalarConditionsJson =
                serde_json::from_str(&r.conditions_json).unwrap_or_default();
            let conditions = RoutingConditions {
                tag_ids: tags_map.remove(&r.id).unwrap_or_default(),
                genre_ids: genres_map.remove(&r.id).unwrap_or_default(),
                quality_profile_ids: profiles_map.remove(&r.id).unwrap_or_default(),
                resolutions: scalar.resolutions,
                hdr_mode: scalar.hdr_mode,
                hdr_formats: scalar.hdr_formats,
                content_ratings: scalar.content_ratings,
                original_languages: scalar.original_languages,
                edition_regex: scalar.edition_regex,
            };
            RoutingRuleView {
                id: RoutingRuleId::new(r.id),
                name: r.name,
                priority: r.priority,
                enabled: r.enabled,
                media_type: MediaType::from_str(&r.media_type).unwrap_or(MediaType::Movie),
                target_library_id: LibraryId::new(r.target_library_id),
                target_library_name: libs
                    .get(&r.target_library_id)
                    .cloned()
                    .unwrap_or_default(),
                target_root_folder_id: RootFolderId::new(r.target_root_folder_id),
                target_root_folder_path: rfs
                    .get(&r.target_root_folder_id)
                    .cloned()
                    .unwrap_or_default(),
                default_label: r.default_label,
                conditions,
                relocate_on_import: r.relocate_on_import,
                auto_move_on_retag: r.auto_move_on_retag,
                import_conflict_policy: ImportConflictPolicy::from_str(&r.import_conflict_policy)
                    .unwrap_or(ImportConflictPolicy::WarnKeepCurrent),
                apply_to_unified_arr: r.apply_to_unified_arr,
                created_at: r.created_at.with_timezone(&Utc),
                updated_at: r.updated_at.with_timezone(&Utc),
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_rule_name_and_label_check_chars_and_control() {
        assert_eq!(
            validate_rule_name(&"進".repeat(100)).unwrap().chars().count(),
            100
        );
        assert!(validate_rule_name("Rule\n1").is_err());
        assert!(validate_optional_label(Some("Label\0Bad")).is_err());
        assert_eq!(validate_optional_label(Some("   ")).unwrap(), None);
    }

    #[test]
    fn normalize_conditions_deduplicates_scalar_lists_case_insensitively() {
        let cond = normalize_and_validate_conditions(RoutingConditions {
            resolutions: vec![
                "2160p".to_string(),
                " 2160P ".to_string(),
                "1080p".to_string(),
            ],
            original_languages: vec!["JA".to_string(), "ja".to_string()],
            ..Default::default()
        })
        .unwrap();
        assert_eq!(cond.resolutions, vec!["2160p", "1080p"]);
        assert_eq!(cond.original_languages, vec!["ja"]);
    }
}
