use std::collections::{BTreeMap, HashMap};

use chrono::Utc;
use marquee_db::entities::{
    quality_profile_format_scores, quality_profile_items, quality_profiles, version_targets,
};
use marquee_db::rollups::recompute_target_rollups;
use marquee_domain::quality::{QualityProfile, QualityTierConfig, SimpleProfileConfig};
use marquee_domain::{
    CustomFormatId, ProfileMode, QualityProfileId, VersionTargetId, VirtualMediaType,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DatabaseTransaction, EntityTrait,
    QueryFilter, QueryOrder, Set,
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
        let global = self.global_size_limits().await?;
        Ok(profile.with_global_size_limits(&global))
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
                        media_type: Set(clean.media_type.as_str().to_string()),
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
        let clean = validate_profile_input(input)?;
        let now = Utc::now().fixed_offset();

        self.db
            .write_tx(|tx| {
                let clean = clean.clone();
                Box::pin(async move {
                    let Some(existing) = quality_profiles::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Quality profile {} not found",
                            id.as_i64()
                        )));
                    };
                    verify_custom_formats_exist(tx, &clean.format_scores).await?;
                    let simple_json = serialize_simple_config(clean.simple_config.as_ref())?;

                    let mut active: quality_profiles::ActiveModel = existing.into();
                    active.name = Set(clean.name.clone());
                    active.media_type = Set(clean.media_type.as_str().to_string());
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
        let _ = self.enqueue_profile_cutoff_recompute(id).await;
        self.get_profile(id).await
    }

    pub async fn delete_profile(&self, id: QualityProfileId) -> Result<(), CoreError> {
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let affected_rule_ids: Vec<i64> =
                        marquee_db::entities::library_routing_rule_profiles::Entity::find()
                            .filter(
                                marquee_db::entities::library_routing_rule_profiles::Column::QualityProfileId
                                    .eq(id.as_i64()),
                            )
                            .all(tx)
                            .await?
                            .into_iter()
                            .map(|r| r.rule_id)
                            .collect();
                    let referencing_targets = version_targets::Entity::find()
                        .filter(version_targets::Column::QualityProfileId.eq(id.as_i64()))
                        .all(tx)
                        .await?;
                    let res = quality_profiles::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Quality profile {} not found",
                            id.as_i64()
                        )));
                    }
                    crate::routing::disable_emptied_routing_rules_tx(tx, &affected_rule_ids)
                        .await?;
                    for target in referencing_targets {
                        recompute_target_rollups(
                            tx,
                            VersionTargetId::new(target.id),
                            None,
                            None,
                        )
                        .await?;
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await?;
        self.invalidate_ruleset();
        Ok(())
    }
}

pub fn profile_view_to_domain(view: &QualityProfileView) -> QualityProfile {
    QualityProfile {
        id: view.id,
        name: view.name.clone(),
        media_type: view.media_type.as_str().to_string(),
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
    let item_rows = quality_profile_items::Entity::find()
        .filter(quality_profile_items::Column::QualityProfileId.is_in(ids.clone()))
        .order_by_asc(quality_profile_items::Column::QualityProfileId)
        .order_by_asc(quality_profile_items::Column::Position)
        .all(conn)
        .await?;
    let score_rows = quality_profile_format_scores::Entity::find()
        .filter(quality_profile_format_scores::Column::QualityProfileId.is_in(ids))
        .all(conn)
        .await?;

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
            media_type,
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
    for (idx, q) in qualities.iter().enumerate() {
        quality_profile_items::ActiveModel {
            quality_profile_id: Set(profile_id),
            position: Set(i32::try_from(idx).unwrap_or(i32::MAX)),
            quality_name: Set(q.name.clone()),
            group_name: Set(q.group.clone()),
            allowed: Set(q.allowed),
            min_mb_per_min: Set(q.min_mb_per_min),
            max_mb_per_min: Set(q.max_mb_per_min),
            ..Default::default()
        }
        .insert(tx)
        .await?;
    }

    quality_profile_format_scores::Entity::delete_many()
        .filter(quality_profile_format_scores::Column::QualityProfileId.eq(profile_id))
        .exec(tx)
        .await?;
    for (cf_id, score) in scores {
        quality_profile_format_scores::ActiveModel {
            quality_profile_id: Set(profile_id),
            custom_format_id: Set(cf_id.as_i64()),
            score: Set(*score),
        }
        .insert(tx)
        .await?;
    }
    Ok(())
}
