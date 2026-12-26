//! Custom format CRUD and conversion between SeaORM models, domain structs, and views.
//!
//! Owns `QualityService` custom-format queries/mutations (`list_custom_formats`, `get_custom_format`,
//! `create_custom_format`, `update_custom_format`, `delete_custom_format`) and condition JSON parsing.
//! Does *not* own profile score weights (`quality::profiles`) or regex evaluation (`marquee_domain`).
//! Invariants: updates and deletes run in `write_tx`, invalidate the compiled ruleset cache, and
//! enqueue cutoff recomputation for every quality profile referencing the mutated custom format.

use chrono::Utc;
use marquee_db::entities::{custom_formats, quality_profile_format_scores};
use marquee_domain::quality::{
    CompiledRuleset, CustomFormat, FormatCondition, categorize_custom_format,
};
use marquee_domain::{CustomFormatId, QualityProfileId};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, Set,
};

use super::types::{CustomFormatView, SaveCustomFormatInput};
use super::validation::validate_custom_format_input;
use super::QualityService;
use crate::error::{CoreError, is_unique_violation};

impl QualityService {
    pub async fn list_custom_formats(&self) -> Result<Vec<CustomFormatView>, CoreError> {
        let rows = custom_formats::Entity::find()
            .order_by_asc(custom_formats::Column::Name)
            .order_by_asc(custom_formats::Column::Id)
            .all(self.db.read().conn())
            .await?;
        let ruleset = self.compiled_ruleset().await?;
        let mut warn_by_id: std::collections::HashMap<CustomFormatId, Vec<marquee_domain::quality::compiled::CompileWarning>> =
            std::collections::HashMap::new();
        for ccf in &ruleset.custom_formats {
            let mut ws = Vec::new();
            for cond in &ccf.conditions {
                if let Some(err) = cond.compiled_pattern.error() {
                    ws.push(marquee_domain::quality::compiled::CompileWarning {
                        source: format!("custom_format:{}", ccf.format.name),
                        pattern: cond.condition.pattern.clone(),
                        error: err.to_string(),
                    });
                }
            }
            if !ws.is_empty() {
                warn_by_id.insert(ccf.format.id, ws);
            }
        }
        Ok(rows
            .into_iter()
            .map(|m| {
                let id = CustomFormatId::new(m.id);
                let warnings = warn_by_id.remove(&id).unwrap_or_default();
                model_to_custom_format_view_with_warnings(m, warnings)
            })
            .collect())
    }

    pub async fn get_custom_format(
        &self,
        id: CustomFormatId,
    ) -> Result<CustomFormatView, CoreError> {
        let Some(row) = custom_formats::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
        else {
            return Err(CoreError::NotFound(format!(
                "Custom format {} not found",
                id.as_i64()
            )));
        };
        Ok(model_to_custom_format_view(row))
    }

    pub async fn create_custom_format(
        &self,
        input: SaveCustomFormatInput,
    ) -> Result<CustomFormatView, CoreError> {
        let clean = validate_custom_format_input(input)?;
        let cond_json =
            serde_json::to_string(&clean.conditions).map_err(|e| CoreError::Internal(e.into()))?;
        let now = Utc::now().fixed_offset();

        let saved = self
            .db
            .write_tx(|tx| {
                let clean = clean.clone();
                let cond_json = cond_json.clone();
                Box::pin(async move {
                    custom_formats::ActiveModel {
                        name: Set(clean.name.clone()),
                        description: Set(clean.description),
                        include_when_renaming: Set(clean.include_when_renaming),
                        conditions_json: Set(cond_json),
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
                                "Custom format '{}' already exists",
                                clean.name
                            ))
                        } else {
                            CoreError::from(e)
                        }
                    })
                })
            })
            .await?;

        self.invalidate_ruleset();
        Ok(model_to_custom_format_view(saved))
    }

    pub async fn update_custom_format(
        &self,
        id: CustomFormatId,
        input: SaveCustomFormatInput,
    ) -> Result<CustomFormatView, CoreError> {
        let clean = validate_custom_format_input(input)?;
        let cond_json =
            serde_json::to_string(&clean.conditions).map_err(|e| CoreError::Internal(e.into()))?;
        let now = Utc::now().fixed_offset();

        let (saved, affected_profiles) = self
            .db
            .write_tx(|tx| {
                let clean = clean.clone();
                let cond_json = cond_json.clone();
                Box::pin(async move {
                    let Some(existing) = custom_formats::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Custom format {} not found",
                            id.as_i64()
                        )));
                    };

                    let affected = profiles_using_custom_format(tx, id.as_i64()).await?;

                    let mut active: custom_formats::ActiveModel = existing.into();
                    active.name = Set(clean.name.clone());
                    active.description = Set(clean.description);
                    active.include_when_renaming = Set(clean.include_when_renaming);
                    active.conditions_json = Set(cond_json);
                    active.updated_at = Set(now);
                    let saved = active.update(tx).await.map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(format!(
                                "Custom format '{}' already exists",
                                clean.name
                            ))
                        } else {
                            CoreError::from(e)
                        }
                    })?;
                    Ok::<_, CoreError>((saved, affected))
                })
            })
            .await?;

        self.invalidate_ruleset();
        for profile_id in affected_profiles {
            if let Err(err) = self.enqueue_profile_cutoff_recompute(profile_id).await {
                tracing::warn!(profile_id = %profile_id, error = %err, "Failed enqueuing profile cutoff recompute after custom format change");
            }
        }
        Ok(model_to_custom_format_view(saved))
    }

    pub async fn delete_custom_format(&self, id: CustomFormatId) -> Result<(), CoreError> {
        let affected_profiles = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let affected = profiles_using_custom_format(tx, id.as_i64()).await?;
                    let res = custom_formats::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Custom format {} not found",
                            id.as_i64()
                        )));
                    }
                    Ok::<_, CoreError>(affected)
                })
            })
            .await?;

        self.invalidate_ruleset();
        for profile_id in affected_profiles {
            if let Err(err) = self.enqueue_profile_cutoff_recompute(profile_id).await {
                tracing::warn!(profile_id = %profile_id, error = %err, "Failed enqueuing profile cutoff recompute after custom format change");
            }
        }
        Ok(())
    }
}

pub(super) fn parse_conditions_json(raw: &str) -> Vec<FormatCondition> {
    serde_json::from_str::<Vec<FormatCondition>>(raw).unwrap_or_default()
}


pub(super) fn model_to_domain_custom_format(m: custom_formats::Model) -> CustomFormat {
    let conditions = parse_conditions_json(&m.conditions_json);
    let category = categorize_custom_format(&m.name, m.description.as_deref(), &conditions).to_string();
    CustomFormat {
        id: CustomFormatId::new(m.id),
        name: m.name,
        description: m.description,
        category,
        include_when_renaming: m.include_when_renaming,
        conditions,
        source: m.source,
        external_id: m.external_id,
    }
}


pub(super) fn model_to_custom_format_view_with_warnings(
    m: custom_formats::Model,
    compile_warnings: Vec<marquee_domain::quality::compiled::CompileWarning>,
) -> CustomFormatView {
    let created_at = m.created_at.with_timezone(&Utc);
    let updated_at = m.updated_at.with_timezone(&Utc);
    let domain_cf = model_to_domain_custom_format(m);
    CustomFormatView {
        id: domain_cf.id,
        name: domain_cf.name,
        description: domain_cf.description,
        category: domain_cf.category,
        include_when_renaming: domain_cf.include_when_renaming,
        conditions: domain_cf.conditions,
        source: domain_cf.source,
        external_id: domain_cf.external_id,
        compile_warnings,
        created_at,
        updated_at,
    }
}

pub(super) fn model_to_custom_format_view(m: custom_formats::Model) -> CustomFormatView {
    let created_at = m.created_at.with_timezone(&Utc);
    let updated_at = m.updated_at.with_timezone(&Utc);
    let domain_cf = model_to_domain_custom_format(m);
    let compiled = CompiledRuleset::from_custom_formats(std::slice::from_ref(&domain_cf));
    CustomFormatView {
        id: domain_cf.id,
        name: domain_cf.name,
        description: domain_cf.description,
        category: domain_cf.category,
        include_when_renaming: domain_cf.include_when_renaming,
        conditions: domain_cf.conditions,
        source: domain_cf.source,
        external_id: domain_cf.external_id,
        compile_warnings: compiled.warnings,
        created_at,
        updated_at,
    }
}


pub(super) async fn profiles_using_custom_format(
    tx: &DatabaseTransaction,
    cf_id: i64,
) -> Result<Vec<QualityProfileId>, CoreError> {
    let rows = quality_profile_format_scores::Entity::find()
        .filter(quality_profile_format_scores::Column::CustomFormatId.eq(cf_id))
        .all(tx)
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| QualityProfileId::new(r.quality_profile_id))
        .collect())
}

