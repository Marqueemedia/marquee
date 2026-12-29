//! Validation, reference checks, join-table persistence, and hydration for routing rules.
//!
//! Owns `validate_rule_name`, `validate_optional_label`, `normalize_and_validate_conditions`,
//! `validate_rule_references_tx`, `replace_rule_joins_tx`, and `hydrate_rules`.
//! Does *not* own rule CRUD/reordering (`routing::rules`) or evaluation (`routing::evaluate`).
//! Invariants: locks `target_root_folder_id` with `.lock_exclusive_pg(tx)`, checks profile
//! `media_type` parity, and rejects control chars and oversized lists/elements.

use std::collections::{BTreeSet, HashMap};
use std::str::FromStr;

use chrono::Utc;
use marquee_db::{
    PgLockExt,
    entities::{
        genres, libraries, library_routing_rule_genres, library_routing_rule_profiles,
        library_routing_rule_tags, library_routing_rules, quality_profiles, root_folders, tags,
    },
};
use marquee_domain::{
    GenreId, ImportConflictPolicy, LibraryId, MediaType, QualityProfileId, RootFolderId,
    RoutingConditions, RoutingRuleId, TagId, compile_edition_regex, normalize_resolution_token,
};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder, Set};

use super::ROUTING_BATCH_CHUNK_SIZE;
use super::types::{RoutingRuleView, ScalarConditionsJson};
use crate::error::{CoreError, is_foreign_key_violation};

const MAX_RULE_NAME_CHARS: usize = 128;
const MAX_DEFAULT_LABEL_CHARS: usize = 64;
const MAX_CONDITIONS_LIST: usize = 200;
const MAX_CONDITION_ELEMENT_CHARS: usize = 64;
pub(super) const MIN_RULE_PRIORITY: i32 = -100_000;
pub(super) const MAX_RULE_PRIORITY: i32 = 100_000;

pub(super) fn validate_rule_priority(priority: i32) -> Result<i32, CoreError> {
    if !(MIN_RULE_PRIORITY..=MAX_RULE_PRIORITY).contains(&priority) {
        return Err(CoreError::validation(
            format!("Routing rule priority must be between {MIN_RULE_PRIORITY} and {MAX_RULE_PRIORITY}"),
            Some("priority"),
        ));
    }
    Ok(priority)
}

pub(super) fn validate_rule_name(raw: &str) -> Result<String, CoreError> {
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

pub(super) fn validate_optional_label(raw: Option<&str>) -> Result<Option<String>, CoreError> {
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

fn dedup_strings_ci(
    items: Vec<String>,
    lowercase: bool,
    field: &str,
) -> Result<Vec<String>, CoreError> {
    if items.len() > MAX_CONDITIONS_LIST {
        return Err(CoreError::validation(
            format!("{field} cannot contain more than {MAX_CONDITIONS_LIST} entries"),
            Some(field),
        ));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(items.len());
    for raw in items {
        if raw.chars().any(char::is_control) {
            return Err(CoreError::validation(
                format!("{field} entries must not contain control characters"),
                Some(field),
            ));
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.chars().count() > MAX_CONDITION_ELEMENT_CHARS {
            return Err(CoreError::validation(
                format!("{field} entries must be at most {MAX_CONDITION_ELEMENT_CHARS} characters"),
                Some(field),
            ));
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
    Ok(out)
}

pub(super) fn normalize_and_validate_conditions(
    mut cond: RoutingConditions,
) -> Result<RoutingConditions, CoreError> {
    if cond.tag_ids.len() > MAX_CONDITIONS_LIST
        || cond.genre_ids.len() > MAX_CONDITIONS_LIST
        || cond.quality_profile_ids.len() > MAX_CONDITIONS_LIST
        || cond.resolutions.len() > MAX_CONDITIONS_LIST
    {
        return Err(CoreError::validation(
            format!("Routing rule condition lists cannot exceed {MAX_CONDITIONS_LIST} entries"),
            Some("conditions"),
        ));
    }
    cond.tag_ids = dedup_preserve_order(cond.tag_ids);
    cond.genre_ids = dedup_preserve_order(cond.genre_ids);
    cond.quality_profile_ids = dedup_preserve_order(cond.quality_profile_ids);
    {
        let mut seen_res = BTreeSet::new();
        let mut norm_res = Vec::with_capacity(cond.resolutions.len());
        for raw in std::mem::take(&mut cond.resolutions) {
            if raw.chars().any(char::is_control) {
                return Err(CoreError::validation(
                    "Resolution entries must not contain control characters",
                    Some("conditions.resolutions"),
                ));
            }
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
    cond.hdr_formats = dedup_strings_ci(cond.hdr_formats, false, "conditions.hdr_formats")?;
    cond.content_ratings =
        dedup_strings_ci(cond.content_ratings, false, "conditions.content_ratings")?;
    cond.original_languages =
        dedup_strings_ci(cond.original_languages, true, "conditions.original_languages")?;
    if let Some(ref raw_pat) = cond.edition_regex
        && raw_pat.chars().any(char::is_control)
    {
        return Err(CoreError::validation(
            "edition_regex must not contain control characters",
            Some("conditions.edition_regex"),
        ));
    }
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

pub(super) fn serialize_scalar_conditions(cond: &RoutingConditions) -> Result<String, CoreError> {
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

pub(super) fn parse_scalar_conditions(rule_id: i64, json: &str) -> ScalarConditionsJson {
    match serde_json::from_str(json) {
        Ok(parsed) => parsed,
        Err(err) => {
            tracing::warn!(
                routing_rule_id = rule_id,
                error = %err,
                "Failed to parse library_routing_rules.conditions_json; defaulting to empty scalar conditions"
            );
            ScalarConditionsJson::default()
        }
    }
}

pub(super) async fn validate_rule_references_tx(
    tx: &sea_orm::DatabaseTransaction,
    media_type: MediaType,
    target_library_id: LibraryId,
    target_root_folder_id: RootFolderId,
    conditions: &RoutingConditions,
) -> Result<(), CoreError> {
    let Some(lib) = libraries::Entity::find_by_id(target_library_id.as_i64())
        .lock_shared_pg(tx)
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

    // Lock the target root folder row on PostgreSQL so delete_root_folder cannot race with
    // creating/updating a routing rule referencing it (fk_lrr_target_root_folder is CASCADE).
    let Some(rf) = root_folders::Entity::find_by_id(target_root_folder_id.as_i64())
        .lock_exclusive_pg(tx)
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
        let mut raw: Vec<i64> = conditions.tag_ids.iter().map(|id| id.as_i64()).collect();
        raw.sort_unstable();
        raw.dedup();
        let mut found = 0usize;
        for chunk in raw.chunks(ROUTING_BATCH_CHUNK_SIZE) {
            found += tags::Entity::find()
                .filter(tags::Column::Id.is_in(chunk.to_vec()))
                .order_by_asc(tags::Column::Id)
                .lock_shared_pg(tx)
                .all(tx)
                .await?
                .len();
        }
        if found != raw.len() {
            return Err(CoreError::validation(
                "One or more referenced tags do not exist",
                Some("conditions.tag_ids"),
            ));
        }
    }

    if !conditions.genre_ids.is_empty() {
        let mut raw: Vec<i64> = conditions.genre_ids.iter().map(|id| id.as_i64()).collect();
        raw.sort_unstable();
        raw.dedup();
        let mut found = 0usize;
        for chunk in raw.chunks(ROUTING_BATCH_CHUNK_SIZE) {
            found += genres::Entity::find()
                .filter(genres::Column::Id.is_in(chunk.to_vec()))
                .order_by_asc(genres::Column::Id)
                .lock_shared_pg(tx)
                .all(tx)
                .await?
                .len();
        }
        if found != raw.len() {
            return Err(CoreError::validation(
                "One or more referenced genres do not exist",
                Some("conditions.genre_ids"),
            ));
        }
    }

    if !conditions.quality_profile_ids.is_empty() {
        let mut raw: Vec<i64> = conditions
            .quality_profile_ids
            .iter()
            .map(|id| id.as_i64())
            .collect();
        raw.sort_unstable();
        raw.dedup();
        let mut found = 0usize;
        for chunk in raw.chunks(ROUTING_BATCH_CHUNK_SIZE) {
            let profiles = quality_profiles::Entity::find()
                .filter(quality_profiles::Column::Id.is_in(chunk.to_vec()))
                .order_by_asc(quality_profiles::Column::Id)
                .lock_shared_pg(tx)
                .all(tx)
                .await?;
            for p in profiles {
                if p.media_type != "any" && p.media_type != media_type.as_str() {
                    return Err(CoreError::validation(
                        format!(
                            "Quality profile '{}' is for '{}' and cannot be used in a '{}' routing rule",
                            p.name,
                            p.media_type,
                            media_type.as_str()
                        ),
                        Some("conditions.quality_profile_ids"),
                    ));
                }
                found += 1;
            }
        }
        if found != raw.len() {
            return Err(CoreError::validation(
                "One or more referenced quality profiles do not exist",
                Some("conditions.quality_profile_ids"),
            ));
        }
    }

    Ok(())
}

pub(super) async fn replace_rule_joins_tx<C: ConnectionTrait>(
    tx: &C,
    rule_id: i64,
    conditions: &RoutingConditions,
) -> Result<(), CoreError> {
    use sea_orm::{QuerySelect, sea_query::OnConflict};

    // Diff-based tag join update
    let existing_tags: BTreeSet<i64> = library_routing_rule_tags::Entity::find()
        .select_only()
        .column(library_routing_rule_tags::Column::TagId)
        .filter(library_routing_rule_tags::Column::RuleId.eq(rule_id))
        .into_tuple::<i64>()
        .all(tx)
        .await?
        .into_iter()
        .collect();
    let desired_tags: BTreeSet<i64> = conditions.tag_ids.iter().map(|id| id.as_i64()).collect();
    let removed_tags: Vec<i64> = existing_tags.difference(&desired_tags).copied().collect();
    for chunk in removed_tags.chunks(ROUTING_BATCH_CHUNK_SIZE) {
        library_routing_rule_tags::Entity::delete_many()
            .filter(library_routing_rule_tags::Column::RuleId.eq(rule_id))
            .filter(library_routing_rule_tags::Column::TagId.is_in(chunk.to_vec()))
            .exec(tx)
            .await?;
    }
    let added_tags: Vec<library_routing_rule_tags::ActiveModel> = desired_tags
        .difference(&existing_tags)
        .copied()
        .map(|tid| library_routing_rule_tags::ActiveModel {
            rule_id: Set(rule_id),
            tag_id: Set(tid),
        })
        .collect();
    for chunk in added_tags.chunks(ROUTING_BATCH_CHUNK_SIZE) {
        match library_routing_rule_tags::Entity::insert_many(chunk.to_vec())
            .on_conflict(
                OnConflict::columns([
                    library_routing_rule_tags::Column::RuleId,
                    library_routing_rule_tags::Column::TagId,
                ])
                .do_nothing()
                .to_owned(),
            )
            .exec(tx)
            .await
        {
            Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
            Err(e) if is_foreign_key_violation(&e) => {
                return Err(CoreError::Conflict(
                    "Referenced tag was removed concurrently".to_string(),
                ));
            }
            Err(e) => return Err(e.into()),
        }
    }

    // Diff-based genre join update
    let existing_genres: BTreeSet<i64> = library_routing_rule_genres::Entity::find()
        .select_only()
        .column(library_routing_rule_genres::Column::GenreId)
        .filter(library_routing_rule_genres::Column::RuleId.eq(rule_id))
        .into_tuple::<i64>()
        .all(tx)
        .await?
        .into_iter()
        .collect();
    let desired_genres: BTreeSet<i64> = conditions.genre_ids.iter().map(|id| id.as_i64()).collect();
    let removed_genres: Vec<i64> = existing_genres.difference(&desired_genres).copied().collect();
    for chunk in removed_genres.chunks(ROUTING_BATCH_CHUNK_SIZE) {
        library_routing_rule_genres::Entity::delete_many()
            .filter(library_routing_rule_genres::Column::RuleId.eq(rule_id))
            .filter(library_routing_rule_genres::Column::GenreId.is_in(chunk.to_vec()))
            .exec(tx)
            .await?;
    }
    let added_genres: Vec<library_routing_rule_genres::ActiveModel> = desired_genres
        .difference(&existing_genres)
        .copied()
        .map(|gid| library_routing_rule_genres::ActiveModel {
            rule_id: Set(rule_id),
            genre_id: Set(gid),
        })
        .collect();
    for chunk in added_genres.chunks(ROUTING_BATCH_CHUNK_SIZE) {
        match library_routing_rule_genres::Entity::insert_many(chunk.to_vec())
            .on_conflict(
                OnConflict::columns([
                    library_routing_rule_genres::Column::RuleId,
                    library_routing_rule_genres::Column::GenreId,
                ])
                .do_nothing()
                .to_owned(),
            )
            .exec(tx)
            .await
        {
            Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
            Err(e) if is_foreign_key_violation(&e) => {
                return Err(CoreError::Conflict(
                    "Referenced genre was removed concurrently".to_string(),
                ));
            }
            Err(e) => return Err(e.into()),
        }
    }

    // Diff-based quality profile join update
    let existing_profiles: BTreeSet<i64> = library_routing_rule_profiles::Entity::find()
        .select_only()
        .column(library_routing_rule_profiles::Column::QualityProfileId)
        .filter(library_routing_rule_profiles::Column::RuleId.eq(rule_id))
        .into_tuple::<i64>()
        .all(tx)
        .await?
        .into_iter()
        .collect();
    let desired_profiles: BTreeSet<i64> = conditions
        .quality_profile_ids
        .iter()
        .map(|id| id.as_i64())
        .collect();
    let removed_profiles: Vec<i64> = existing_profiles
        .difference(&desired_profiles)
        .copied()
        .collect();
    for chunk in removed_profiles.chunks(ROUTING_BATCH_CHUNK_SIZE) {
        library_routing_rule_profiles::Entity::delete_many()
            .filter(library_routing_rule_profiles::Column::RuleId.eq(rule_id))
            .filter(library_routing_rule_profiles::Column::QualityProfileId.is_in(chunk.to_vec()))
            .exec(tx)
            .await?;
    }
    let added_profiles: Vec<library_routing_rule_profiles::ActiveModel> = desired_profiles
        .difference(&existing_profiles)
        .copied()
        .map(|pid| library_routing_rule_profiles::ActiveModel {
            rule_id: Set(rule_id),
            quality_profile_id: Set(pid),
        })
        .collect();
    for chunk in added_profiles.chunks(ROUTING_BATCH_CHUNK_SIZE) {
        match library_routing_rule_profiles::Entity::insert_many(chunk.to_vec())
            .on_conflict(
                OnConflict::columns([
                    library_routing_rule_profiles::Column::RuleId,
                    library_routing_rule_profiles::Column::QualityProfileId,
                ])
                .do_nothing()
                .to_owned(),
            )
            .exec(tx)
            .await
        {
            Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
            Err(e) if is_foreign_key_violation(&e) => {
                return Err(CoreError::Conflict(
                    "Referenced quality profile was removed concurrently".to_string(),
                ));
            }
            Err(e) => return Err(e.into()),
        }
    }

    Ok(())
}

pub(super) async fn hydrate_rules<C: ConnectionTrait>(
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
            let scalar = parse_scalar_conditions(r.id, &r.conditions_json);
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
        assert!(validate_rule_priority(MAX_RULE_PRIORITY + 1).is_err());
        assert!(validate_rule_priority(MIN_RULE_PRIORITY - 1).is_err());
    }

    #[test]
    fn normalize_conditions_deduplicates_scalar_lists_and_rejects_control_chars() {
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

        assert!(
            normalize_and_validate_conditions(RoutingConditions {
                hdr_formats: vec!["DV\nHDR".to_string()],
                ..Default::default()
            })
            .is_err()
        );
    }
}
