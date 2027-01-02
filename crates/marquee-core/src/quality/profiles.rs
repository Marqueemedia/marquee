//! Quality profile CRUD, domain conversion, and effective global size-limit merging.
//!
//! Owns `QualityService` profile queries/mutations (`list_profiles`, `get_profile`, `create_profile`,
//! `update_profile`, `delete_profile`, `get_effective_domain_profile`) and `profile_view_to_domain`.
//! Does *not* own custom formats (`quality::custom_formats`) or profile sync (`quality::sync`).
//! Invariants: reads use `ReadDb`; writes atomically replace tier/score children in `write_tx`,
//! invalidate the compiled ruleset cache, and enqueue cutoff recomputation.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::Utc;
use marquee_db::PgLockExt;
use marquee_db::entities::{
    libraries, library_routing_rule_profiles, library_routing_rules,
    quality_profile_format_scores, quality_profile_items, quality_profiles, version_targets,
};
use marquee_db::rollups::recompute_target_rollups;
use marquee_domain::quality::{QualityProfile, QualityTierConfig, SimpleProfileConfig};
use marquee_domain::{
    CustomFormatId, ProfileMode, QualityProfileId, VersionTargetId, VirtualMediaType,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DatabaseTransaction, EntityTrait,
    QueryFilter, QueryOrder, QuerySelect, Set,
};

use super::types::{QualityProfileView, SaveQualityProfileInput};
use super::validation::{
    serialize_simple_config, validate_profile_input, verify_custom_formats_exist,
};
use super::QualityService;
use crate::error::{CoreError, is_unique_violation};

impl QualityService {
    pub async fn list_profiles(&self) -> Result<Vec<QualityProfileView>, CoreError> {
        let conn = self.db.read().conn();
        let rows = quality_profiles::Entity::find()
            .order_by_asc(quality_profiles::Column::Name)
            .all(conn)
            .await?;
        hydrate_profiles(conn, rows).await
    }

    pub async fn get_profile(
        &self,
        id: QualityProfileId,
    ) -> Result<QualityProfileView, CoreError> {
        let conn = self.db.read().conn();
        let Some(row) = quality_profiles::Entity::find_by_id(id.as_i64())
            .one(conn)
            .await?
        else {
            return Err(CoreError::NotFound(format!(
                "Quality profile {} not found",
                id.as_i64()
            )));
        };
        let mut views = hydrate_profiles(conn, vec![row]).await?;
        Ok(views.remove(0))
    }

    pub async fn get_domain_profile(
        &self,
        id: QualityProfileId,
    ) -> Result<QualityProfile, CoreError> {
        let view = self.get_profile(id).await?;
        Ok(profile_view_to_domain(&view))
    }

    /// Load the domain [`QualityProfile`] with global `quality_definitions` MB/min size limits
    /// merged into any tier that does not specify explicit per-profile overrides.
    pub async fn get_effective_domain_profile(
        &self,
        id: QualityProfileId,
    ) -> Result<QualityProfile, CoreError> {
        let profile = self.get_domain_profile(id).await?;
        let global = self
            .global_size_limits_for_media_type(&profile.media_type)
            .await?;
        Ok(profile.with_resolved_size_limits(&global))
    }

    pub async fn list_simple_domain_profiles_for_media_type(
        &self,
        media_type: marquee_domain::MediaType,
    ) -> Result<Vec<QualityProfile>, CoreError> {
        let conn = self.db.read().conn();
        let rows = quality_profiles::Entity::find()
            .filter(quality_profiles::Column::MediaType.eq(media_type.as_str()))
            .filter(quality_profiles::Column::Mode.eq(ProfileMode::Simple.as_str()))
            .order_by_asc(quality_profiles::Column::Id)
            .all(conn)
            .await?;
        let views = hydrate_profiles(conn, rows).await?;
        Ok(views.iter().map(profile_view_to_domain).collect())
    }

    /// Look up the trimmed, non-empty `default_label` for a single quality profile (`ReadDb`).
    pub async fn default_label_for_profile(
        &self,
        id: QualityProfileId,
    ) -> Result<Option<String>, CoreError> {
        let conn = self.db.read().conn();
        let row = quality_profiles::Entity::find_by_id(id.as_i64())
            .select_only()
            .column(quality_profiles::Column::DefaultLabel)
            .into_tuple::<Option<String>>()
            .one(conn)
            .await?;
        Ok(row
            .flatten()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()))
    }

    /// Preload all non-empty profile `default_label`s keyed by profile ID (`ReadDb`).
    pub async fn list_profile_default_labels(&self) -> Result<HashMap<i64, String>, CoreError> {
        let conn = self.db.read().conn();
        let rows = quality_profiles::Entity::find()
            .select_only()
            .column(quality_profiles::Column::Id)
            .column(quality_profiles::Column::DefaultLabel)
            .filter(quality_profiles::Column::DefaultLabel.is_not_null())
            .into_tuple::<(i64, Option<String>)>()
            .all(conn)
            .await?;
        let mut out = HashMap::with_capacity(rows.len());
        for (id, label_opt) in rows {
            if let Some(lbl) = label_opt
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            {
                out.insert(id, lbl);
            }
        }
        Ok(out)
    }

    pub async fn create_profile(
        &self,
        input: SaveQualityProfileInput,
    ) -> Result<QualityProfileView, CoreError> {
        let clean = validate_profile_input(input)?;
        let now = Utc::now().fixed_offset();

        let id = self
            .db
            .write_tx(|tx| {
                let clean = clean.clone();
                Box::pin(async move {
                    verify_custom_formats_exist(tx, &clean.format_scores).await?;
                    let simple_json = serialize_simple_config(clean.simple_config.as_ref())?;
                    let inserted = quality_profiles::ActiveModel {
                        name: Set(clean.name.clone()),
                        default_label: Set(clean.default_label.clone()),
                        media_type: Set(clean.media_type.as_str().to_string()),
                        language: Set(clean.language.clone()),
                        mode: Set(clean.mode.as_str().to_string()),
                        upgrade_allowed: Set(clean.upgrade_allowed),
                        cutoff_quality: Set(clean.cutoff_quality),
                        min_format_score: Set(clean.min_format_score),
                        cutoff_format_score: Set(clean.cutoff_format_score),
                        min_upgrade_increment: Set(clean.min_upgrade_increment),
                        simple_config_json: Set(simple_json),
                        source: Set("custom".to_string()),
                        external_id: Set(None),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(format!(
                                "Quality profile '{}' already exists",
                                clean.name
                            ))
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    replace_profile_children(tx, inserted.id, &clean.qualities, &clean.format_scores)
                        .await?;
                    Ok::<_, CoreError>(QualityProfileId::new(inserted.id))
                })
            })
            .await?;

        self.get_profile(id).await
    }

    pub async fn update_profile(
        &self,
        id: QualityProfileId,
        input: SaveQualityProfileInput,
    ) -> Result<QualityProfileView, CoreError> {
        let label_patch = Some(input.default_label.clone());
        self.update_profile_with_label_patch(id, input, label_patch)
            .await
    }

    /// Updates a quality profile while distinguishing an omitted `default_label` (`None`,
    /// preserves existing value) from an explicit clear (`Some(None)` / `Some(Some(""))`) or new
    /// value (`Some(Some(v))`).
    pub async fn update_profile_with_label_patch(
        &self,
        id: QualityProfileId,
        mut input: SaveQualityProfileInput,
        default_label_patch: Option<Option<String>>,
    ) -> Result<QualityProfileView, CoreError> {
        input.default_label = default_label_patch.clone().flatten();
        let clean = validate_profile_input(input)?;
        let keep_existing_label = default_label_patch.is_none();
        let now = Utc::now().fixed_offset();

        self.db
            .write_tx_retry(|tx| {
                let clean = clean.clone();
                Box::pin(async move {
                    // Canonical PG lock order: `libraries -> quality_profiles -> library_routing_rules`.
                    let _ = libraries::Entity::find()
                        .filter(
                            sea_orm::Condition::any()
                                .add(libraries::Column::DefaultQualityProfileId.eq(id.as_i64()))
                                .add(
                                    libraries::Column::DefaultDailyQualityProfileId
                                        .eq(id.as_i64()),
                                )
                                .add(libraries::Column::ScanQualityProfileId.eq(id.as_i64())),
                        )
                        .order_by_asc(libraries::Column::Id)
                        .lock_shared_pg(tx)
                        .all(tx)
                        .await?;
                    let Some(existing) = quality_profiles::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Quality profile {} not found",
                            id.as_i64()
                        )));
                    };
                    if clean.media_type != VirtualMediaType::Any
                        && clean.media_type.as_str() != existing.media_type
                        && let Some(reason) =
                            find_incompatible_profile_ref_tx(tx, id.as_i64(), clean.media_type)
                                .await?
                    {
                        return Err(CoreError::Conflict(reason));
                    }
                    verify_custom_formats_exist(tx, &clean.format_scores).await?;
                    let simple_json = serialize_simple_config(clean.simple_config.as_ref())?;

                    let preserved_label = existing.default_label.clone();
                    let mut active: quality_profiles::ActiveModel = existing.into();
                    active.name = Set(clean.name.clone());
                    active.default_label = Set(if keep_existing_label {
                        preserved_label
                    } else {
                        clean.default_label.clone()
                    });
                    active.media_type = Set(clean.media_type.as_str().to_string());
                    active.language = Set(clean.language.clone());
                    active.mode = Set(clean.mode.as_str().to_string());
                    active.upgrade_allowed = Set(clean.upgrade_allowed);
                    active.cutoff_quality = Set(clean.cutoff_quality);
                    active.min_format_score = Set(clean.min_format_score);
                    active.cutoff_format_score = Set(clean.cutoff_format_score);
                    active.min_upgrade_increment = Set(clean.min_upgrade_increment);
                    active.simple_config_json = Set(simple_json);
                    active.updated_at = Set(now);
                    active.update(tx).await.map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(format!(
                                "Quality profile '{}' already exists",
                                clean.name
                            ))
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    replace_profile_children(tx, id.as_i64(), &clean.qualities, &clean.format_scores)
                        .await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        self.invalidate_ruleset();
        if let Err(err) = self.enqueue_profile_cutoff_recompute(id).await {
            tracing::warn!(profile_id = %id, error = %err, "Failed enqueuing profile cutoff recompute after update");
        }
        self.get_profile(id).await
    }

    pub async fn delete_profile(&self, id: QualityProfileId) -> Result<(), CoreError> {
        let detached_target_ids = self
            .db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    // Canonical PG lock order:
                    // `libraries -> quality_profiles -> library_routing_rules -> version_targets`.
                    let _ = libraries::Entity::find()
                        .filter(
                            sea_orm::Condition::any()
                                .add(libraries::Column::DefaultQualityProfileId.eq(id.as_i64()))
                                .add(
                                    libraries::Column::DefaultDailyQualityProfileId
                                        .eq(id.as_i64()),
                                )
                                .add(libraries::Column::ScanQualityProfileId.eq(id.as_i64())),
                        )
                        .order_by_asc(libraries::Column::Id)
                        .lock_exclusive_pg(tx)
                        .all(tx)
                        .await?;
                    let Some(_existing) = quality_profiles::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Quality profile {} not found",
                            id.as_i64()
                        )));
                    };
                    let affected_rule_ids: Vec<i64> =
                        library_routing_rule_profiles::Entity::find()
                            .select_only()
                            .column(library_routing_rule_profiles::Column::RuleId)
                            .filter(
                                library_routing_rule_profiles::Column::QualityProfileId
                                    .eq(id.as_i64()),
                            )
                            .into_tuple::<i64>()
                            .all(tx)
                            .await?
                            .into_iter()
                            .collect::<BTreeSet<_>>()
                            .into_iter()
                            .collect();
                    for chunk in affected_rule_ids.chunks(500) {
                        let _ = library_routing_rules::Entity::find()
                            .filter(library_routing_rules::Column::Id.is_in(chunk.to_vec()))
                            .order_by_asc(library_routing_rules::Column::Id)
                            .lock_exclusive_pg(tx)
                            .all(tx)
                            .await?;
                    }
                    let target_ids: Vec<i64> = version_targets::Entity::find()
                        .select_only()
                        .column(version_targets::Column::Id)
                        .filter(version_targets::Column::QualityProfileId.eq(id.as_i64()))
                        .order_by_asc(version_targets::Column::Id)
                        .lock_exclusive_pg(tx)
                        .into_tuple()
                        .all(tx)
                        .await?;
                    // Reset `libraries` using `explicit` mode before `ON DELETE SET NULL` leaves
                    // them with `scan_quality_profile_mode = 'explicit'` and a NULL profile ID.
                    libraries::Entity::update_many()
                        .col_expr(
                            libraries::Column::ScanQualityProfileMode,
                            sea_orm::sea_query::Expr::value("none"),
                        )
                        .col_expr(
                            libraries::Column::ScanQualityProfileId,
                            sea_orm::sea_query::Expr::value(Option::<i64>::None),
                        )
                        .filter(libraries::Column::ScanQualityProfileId.eq(id.as_i64()))
                        .filter(libraries::Column::ScanQualityProfileMode.eq("explicit"))
                        .exec(tx)
                        .await?;
                    let res = quality_profiles::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await
                        .map_err(|e| {
                            if crate::error::is_foreign_key_violation(&e) {
                                CoreError::Conflict(
                                    "Cannot delete quality profile because it is referenced by existing records"
                                        .to_string(),
                                )
                            } else {
                                CoreError::from(e)
                            }
                        })?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Quality profile {} not found",
                            id.as_i64()
                        )));
                    }
                    crate::routing::disable_emptied_routing_rules_tx(tx, &affected_rule_ids)
                        .await?;
                    if target_ids.len() <= 50 {
                        for tid in &target_ids {
                            recompute_target_rollups(tx, VersionTargetId::new(*tid), None, None)
                                .await?;
                        }
                        Ok::<_, CoreError>(Vec::new())
                    } else {
                        Ok::<_, CoreError>(target_ids)
                    }
                })
            })
            .await?;
        self.invalidate_ruleset();
        if !detached_target_ids.is_empty()
            && let Err(err) = self
                .enqueue_detached_targets_recompute(id, detached_target_ids)
                .await
        {
            tracing::warn!(
                profile_id = %id,
                error = %err,
                "Failed enqueuing detached target rollup recompute after profile deletion"
            );
        }
        Ok(())
    }
}

/// Check whether narrowing `quality_profiles.media_type` to `new_media` conflicts with any
/// referencing library or routing rule. Assumes `quality_profiles(profile_id)` is already locked
/// and referencing `libraries` are locked in canonical order.
pub(super) async fn find_incompatible_profile_ref_tx(
    tx: &DatabaseTransaction,
    profile_id: i64,
    new_media: VirtualMediaType,
) -> Result<Option<String>, CoreError> {
    if new_media == VirtualMediaType::Any {
        return Ok(None);
    }
    let bad_lib = libraries::Entity::find()
        .filter(
            sea_orm::Condition::any()
                .add(libraries::Column::DefaultQualityProfileId.eq(profile_id))
                .add(libraries::Column::DefaultDailyQualityProfileId.eq(profile_id))
                .add(libraries::Column::ScanQualityProfileId.eq(profile_id)),
        )
        .filter(libraries::Column::MediaType.ne(new_media.as_str()))
        .order_by_asc(libraries::Column::Id)
        .one(tx)
        .await?;
    if let Some(lib) = bad_lib {
        return Ok(Some(format!(
            "Cannot change quality profile media_type to '{}' while library '{}' ({}) references it",
            new_media.as_str(),
            lib.name,
            lib.media_type
        )));
    }
    let rule_ids: Vec<i64> = library_routing_rule_profiles::Entity::find()
        .select_only()
        .column(library_routing_rule_profiles::Column::RuleId)
        .filter(library_routing_rule_profiles::Column::QualityProfileId.eq(profile_id))
        .into_tuple::<i64>()
        .all(tx)
        .await?
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    for chunk in rule_ids.chunks(500) {
        let rules = library_routing_rules::Entity::find()
            .filter(library_routing_rules::Column::Id.is_in(chunk.to_vec()))
            .order_by_asc(library_routing_rules::Column::Id)
            .lock_shared_pg(tx)
            .all(tx)
            .await?;
        if let Some(rule) = rules.into_iter().find(|r| r.media_type != new_media.as_str()) {
            return Ok(Some(format!(
                "Cannot change quality profile media_type to '{}' while routing rule '{}' ({}) references it",
                new_media.as_str(),
                rule.name,
                rule.media_type
            )));
        }
    }
    Ok(None)
}

pub fn profile_view_to_domain(view: &QualityProfileView) -> QualityProfile {
    QualityProfile {
        id: view.id,
        name: view.name.clone(),
        media_type: view.media_type.as_str().to_string(),
        language: view.language.clone(),
        upgrade_allowed: view.upgrade_allowed,
        cutoff_quality: view.cutoff_quality.clone(),
        min_format_score: view.min_format_score,
        cutoff_format_score: view.cutoff_format_score,
        min_upgrade_increment: view.min_upgrade_increment,
        qualities: view.qualities.clone(),
        format_scores: view.format_scores.clone(),
        source: view.source.clone(),
        external_id: view.external_id.clone(),
        simple_config: if view.mode == ProfileMode::Simple {
            Some(view.simple_config.clone().unwrap_or_default())
        } else {
            None
        },
    }
}

pub(super) async fn hydrate_profiles(
    conn: &DatabaseConnection,
    rows: Vec<quality_profiles::Model>,
) -> Result<Vec<QualityProfileView>, CoreError> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let mut item_rows = Vec::new();
    let mut score_rows = Vec::new();
    for chunk in ids.chunks(500) {
        let chunk_vec = chunk.to_vec();
        item_rows.extend(
            quality_profile_items::Entity::find()
                .filter(quality_profile_items::Column::QualityProfileId.is_in(chunk_vec.clone()))
                .order_by_asc(quality_profile_items::Column::QualityProfileId)
                .order_by_asc(quality_profile_items::Column::Position)
                .all(conn)
                .await?,
        );
        score_rows.extend(
            quality_profile_format_scores::Entity::find()
                .filter(
                    quality_profile_format_scores::Column::QualityProfileId.is_in(chunk_vec),
                )
                .all(conn)
                .await?,
        );
    }

    let mut items_map: HashMap<i64, Vec<QualityTierConfig>> = HashMap::new();
    for item in item_rows {
        items_map
            .entry(item.quality_profile_id)
            .or_default()
            .push(QualityTierConfig {
                name: item.quality_name,
                allowed: item.allowed,
                min_mb_per_min: item.min_mb_per_min,
                max_mb_per_min: item.max_mb_per_min,
                preferred_mb_per_min: item.preferred_mb_per_min,
                group: item.group_name,
            });
    }

    let mut scores_map: HashMap<i64, BTreeMap<CustomFormatId, i32>> = HashMap::new();
    for score in score_rows {
        scores_map
            .entry(score.quality_profile_id)
            .or_default()
            .insert(CustomFormatId::new(score.custom_format_id), score.score);
    }

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let qualities = items_map.remove(&row.id).unwrap_or_default();
        let format_scores = scores_map.remove(&row.id).unwrap_or_default();
        let media_type = row
            .media_type
            .parse::<VirtualMediaType>()
            .unwrap_or(VirtualMediaType::Any);
        let mode = row
            .mode
            .parse::<ProfileMode>()
            .unwrap_or(ProfileMode::Advanced);
        let simple_config = if mode == ProfileMode::Simple {
            row.simple_config_json
                .as_deref()
                .and_then(|s| serde_json::from_str::<SimpleProfileConfig>(s).ok())
        } else {
            None
        };
        out.push(QualityProfileView {
            id: QualityProfileId::new(row.id),
            name: row.name,
            default_label: row.default_label,
            media_type,
            language: row.language,
            mode,
            upgrade_allowed: row.upgrade_allowed,
            cutoff_quality: row.cutoff_quality,
            min_format_score: row.min_format_score,
            cutoff_format_score: row.cutoff_format_score,
            min_upgrade_increment: row.min_upgrade_increment,
            qualities,
            format_scores,
            simple_config,
            source: row.source,
            external_id: row.external_id,
            external_slug: row.external_slug,
            created_at: row.created_at.with_timezone(&Utc),
            updated_at: row.updated_at.with_timezone(&Utc),
        });
    }
    Ok(out)
}

pub(super) async fn replace_profile_children(
    tx: &DatabaseTransaction,
    profile_id: i64,
    qualities: &[QualityTierConfig],
    scores: &BTreeMap<CustomFormatId, i32>,
) -> Result<(), CoreError> {
    quality_profile_items::Entity::delete_many()
        .filter(quality_profile_items::Column::QualityProfileId.eq(profile_id))
        .exec(tx)
        .await?;
    let item_models: Vec<quality_profile_items::ActiveModel> = qualities
        .iter()
        .enumerate()
        .map(|(idx, q)| quality_profile_items::ActiveModel {
            quality_profile_id: Set(profile_id),
            position: Set(i32::try_from(idx).unwrap_or(i32::MAX)),
            quality_name: Set(q.name.clone()),
            group_name: Set(q.group.clone()),
            allowed: Set(q.allowed),
            min_mb_per_min: Set(q.min_mb_per_min),
            max_mb_per_min: Set(q.max_mb_per_min),
            preferred_mb_per_min: Set(q.preferred_mb_per_min),
            ..Default::default()
        })
        .collect();
    for chunk in item_models.chunks(500) {
        quality_profile_items::Entity::insert_many(chunk.to_vec())
            .exec(tx)
            .await?;
    }

    // Diff-based update on `quality_profile_format_scores` (avoid DELETE ALL + re-INSERT
    // lock churn on concurrent custom-format deletions).
    let existing_scores: HashMap<i64, i32> = quality_profile_format_scores::Entity::find()
        .filter(quality_profile_format_scores::Column::QualityProfileId.eq(profile_id))
        .all(tx)
        .await?
        .into_iter()
        .map(|s| (s.custom_format_id, s.score))
        .collect();
    let desired_scores: BTreeMap<i64, i32> = scores
        .iter()
        .map(|(cf_id, score)| (cf_id.as_i64(), *score))
        .collect();
    let mut removed_cf_ids: Vec<i64> = existing_scores
        .keys()
        .copied()
        .filter(|cf_id| !desired_scores.contains_key(cf_id))
        .collect();
    removed_cf_ids.sort_unstable();
    for chunk in removed_cf_ids.chunks(500) {
        quality_profile_format_scores::Entity::delete_many()
            .filter(quality_profile_format_scores::Column::QualityProfileId.eq(profile_id))
            .filter(
                quality_profile_format_scores::Column::CustomFormatId.is_in(chunk.to_vec()),
            )
            .exec(tx)
            .await?;
    }
    let upsert_models: Vec<quality_profile_format_scores::ActiveModel> = desired_scores
        .into_iter()
        .filter(|(cf_id, score)| existing_scores.get(cf_id).copied() != Some(*score))
        .map(|(cf_id, score)| quality_profile_format_scores::ActiveModel {
            quality_profile_id: Set(profile_id),
            custom_format_id: Set(cf_id),
            score: Set(score),
        })
        .collect();
    for chunk in upsert_models.chunks(500) {
        match quality_profile_format_scores::Entity::insert_many(chunk.to_vec())
            .on_conflict(
                sea_orm::sea_query::OnConflict::columns([
                    quality_profile_format_scores::Column::QualityProfileId,
                    quality_profile_format_scores::Column::CustomFormatId,
                ])
                .update_column(quality_profile_format_scores::Column::Score)
                .to_owned(),
            )
            .exec(tx)
            .await
        {
            Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use marquee_domain::quality::{ScoreContext, default_all_tiers};

    #[tokio::test]
    async fn clone_simple_to_advanced_translates_rules_without_modifying_original() {
        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
        let quality = QualityService::new(db);

        let mut tiers = default_all_tiers(false);
        for t in &mut tiers {
            if matches!(t.name.as_str(), "WEBDL-1080p" | "Bluray-1080p") {
                t.allowed = true;
            }
        }
        let simple = quality
            .create_profile(SaveQualityProfileInput {
                default_label: None,
                name: "Living Room".to_string(),
                media_type: VirtualMediaType::Movie,
                language: "any".to_string(),
                mode: ProfileMode::Simple,
                upgrade_allowed: true,
                cutoff_quality: "Bluray-1080p".to_string(),
                min_format_score: 0,
                cutoff_format_score: 0,
                min_upgrade_increment: 1,
                qualities: tiers,
                format_scores: BTreeMap::new(),
                simple_config: Some(SimpleProfileConfig {
                    hdr_mode: "prefer_dv_hdr10_fallback".to_string(),
                    audio_mode: "streaming_surround".to_string(),
                    codec: "h265".to_string(),
                    block_av1: true,
                    block_junk: true,
                    block_known_bad_groups: true,
                    prefer_groups: vec!["FLUX".to_string()],
                    avoid_groups: vec!["BADGRP".to_string()],
                    ..SimpleProfileConfig::default()
                }),
            })
            .await
            .unwrap();

        let cloned = quality
            .clone_simple_to_advanced(simple.id, None)
            .await
            .unwrap();
        assert_ne!(cloned.id, simple.id);
        assert_eq!(cloned.name, "Living Room (Advanced)");
        assert_eq!(cloned.mode, ProfileMode::Advanced);
        assert!(cloned.simple_config.is_none());
        assert!(!cloned.format_scores.is_empty());

        // Original Simple profile must remain completely untouched
        let reloaded_simple = quality.get_profile(simple.id).await.unwrap();
        assert_eq!(reloaded_simple.mode, ProfileMode::Simple);
        assert!(reloaded_simple.simple_config.is_some());
        assert!(reloaded_simple.format_scores.is_empty());

        // Translated Advanced profile rejects AV1 and boosts FLUX HDR
        let av1 = quality
            .score_release_for_profile(
                cloned.id,
                "Movie.2024.1080p.WEB-DL.AV1-GRP",
                &ScoreContext::default(),
            )
            .await
            .unwrap();
        assert!(!av1.accepted, "translated Advanced profile must block AV1");

        let flux = quality
            .score_release_for_profile(
                cloned.id,
                "Movie.2024.1080p.BluRay.HDR10.DDP5.1.x265-FLUX",
                &ScoreContext::default(),
            )
            .await
            .unwrap();
        assert!(flux.accepted);
        assert!(
            flux.custom_format_score >= 600,
            "expected HDR + surround + h265 + FLUX score, got {}",
            flux.custom_format_score
        );
    }
}
