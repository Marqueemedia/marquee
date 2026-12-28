//! Global quality-definition MB/min size limits and preset application.
//!
//! Owns `list_quality_definitions`, `update_quality_definition`, `apply_size_limit_preset`, and
//! `global_size_limits` over `quality_definitions`. Does *not* own per-profile tier overrides
//! (`quality::profiles`) or preset definitions (`marquee_domain::quality::preset_size_limits`).
//! Invariants: reads use `ReadDb`; updates enforce finite non-negative bounds (`min <= pref <= max`)
//! and clamp existing preferred values when applying presets in `write_tx`.

use marquee_db::entities::quality_definitions;
use marquee_domain::QualityDefinitionId;
use marquee_domain::quality::{GlobalSizeLimits, TierSizeLimit, preset_size_limits_for_media_type};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};

use super::types::{QualityDefinitionView, UpdateQualityDefinitionInput};
use super::QualityService;
use crate::error::CoreError;

pub const MAX_MB_PER_MIN: f64 = 10_000.0;

fn validate_definition_input(input: &UpdateQualityDefinitionInput) -> Result<Option<String>, CoreError> {
    if !input.min_mb_per_min.is_finite() || !(0.0..=MAX_MB_PER_MIN).contains(&input.min_mb_per_min) {
        return Err(CoreError::validation(
            format!("min_mb_per_min must be a finite number between 0 and {MAX_MB_PER_MIN}"),
            Some("min_mb_per_min"),
        ));
    }
    if let Some(max) = input.max_mb_per_min
        && (!max.is_finite()
            || !(0.0..=MAX_MB_PER_MIN).contains(&max)
            || max < input.min_mb_per_min)
    {
        return Err(CoreError::validation(
            format!(
                "max_mb_per_min must be finite, between min_mb_per_min and {MAX_MB_PER_MIN}"
            ),
            Some("max_mb_per_min"),
        ));
    }
    if let Some(pref) = input.preferred_mb_per_min {
        if !pref.is_finite() || !(input.min_mb_per_min..=MAX_MB_PER_MIN).contains(&pref) {
            return Err(CoreError::validation(
                format!(
                    "preferred_mb_per_min must be finite, between min_mb_per_min and {MAX_MB_PER_MIN}"
                ),
                Some("preferred_mb_per_min"),
            ));
        }
        if let Some(max) = input.max_mb_per_min
            && pref > max
        {
            return Err(CoreError::validation(
                "preferred_mb_per_min must not exceed max_mb_per_min",
                Some("preferred_mb_per_min"),
            ));
        }
    }

    input
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            if s.len() > 64 {
                Err(CoreError::validation(
                    "Quality definition title must not exceed 64 characters",
                    Some("title"),
                ))
            } else {
                Ok(s.to_string())
            }
        })
        .transpose()
}

fn parse_definition_media_type(raw: &str) -> Result<&'static str, CoreError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "movie" | "movies" => Ok("movie"),
        "series" | "tv" | "anime" => Ok("series"),
        _ => Err(CoreError::validation(
            "media_type must be 'movie' or 'series'",
            Some("media_type"),
        )),
    }
}

fn normalize_definition_media_type(raw: &str) -> &'static str {
    if matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "series" | "tv" | "anime"
    ) {
        "series"
    } else {
        "movie"
    }
}

impl QualityService {
    pub async fn list_quality_definitions(&self) -> Result<Vec<QualityDefinitionView>, CoreError> {
        self.list_quality_definitions_filtered(None).await
    }

    pub async fn list_quality_definitions_filtered(
        &self,
        media_type: Option<&str>,
    ) -> Result<Vec<QualityDefinitionView>, CoreError> {
        let mut query = quality_definitions::Entity::find()
            .order_by_asc(quality_definitions::Column::MediaType)
            .order_by_asc(quality_definitions::Column::Id);
        if let Some(mt) = media_type.map(str::trim).filter(|s| !s.is_empty()) {
            query = query
                .filter(quality_definitions::Column::MediaType.eq(parse_definition_media_type(mt)?));
        }
        let rows = query.all(self.db.read().conn()).await?;
        Ok(rows.into_iter().map(model_to_definition_view).collect())
    }

    pub async fn update_quality_definition(
        &self,
        id: QualityDefinitionId,
        input: UpdateQualityDefinitionInput,
    ) -> Result<QualityDefinitionView, CoreError> {
        let mut updated = self
            .bulk_update_quality_definitions(vec![(id, input)])
            .await?;
        Ok(updated.remove(0))
    }

    /// Atomically updates one or more quality definitions inside a single `write_tx_retry`.
    pub async fn bulk_update_quality_definitions(
        &self,
        updates: Vec<(QualityDefinitionId, UpdateQualityDefinitionInput)>,
    ) -> Result<Vec<QualityDefinitionView>, CoreError> {
        if updates.is_empty() {
            return Ok(Vec::new());
        }
        let mut validated = Vec::with_capacity(updates.len());
        for (id, input) in updates {
            let clean_title = validate_definition_input(&input)?;
            validated.push((id, input, clean_title));
        }
        validated.sort_by_key(|(id, _, _)| id.as_i64());

        let rows = self
            .db
            .write_tx_retry(|tx| {
                let validated = validated.clone();
                Box::pin(async move {
                    let mut out = Vec::with_capacity(validated.len());
                    for (id, input, clean_title) in validated {
                        let Some(existing) = quality_definitions::Entity::find_by_id(id.as_i64())
                            .one(tx)
                            .await?
                        else {
                            return Err(CoreError::NotFound(format!(
                                "Quality definition {} not found",
                                id.as_i64()
                            )));
                        };
                        let mut active: quality_definitions::ActiveModel = existing.into();
                        if let Some(title) = clean_title {
                            active.title = Set(title);
                        }
                        active.min_mb_per_min = Set(input.min_mb_per_min);
                        active.max_mb_per_min = Set(input.max_mb_per_min);
                        active.preferred_mb_per_min = Set(input.preferred_mb_per_min);
                        out.push(active.update(tx).await?);
                    }
                    Ok::<_, CoreError>(out)
                })
            })
            .await?;

        Ok(rows.into_iter().map(model_to_definition_view).collect())
    }

    pub async fn apply_size_limit_preset(
        &self,
        preset: &str,
    ) -> Result<Vec<QualityDefinitionView>, CoreError> {
        self.apply_size_limit_preset_for_media_type(preset, None)
            .await
    }

    pub async fn apply_size_limit_preset_for_media_type(
        &self,
        preset: &str,
        media_type: Option<&str>,
    ) -> Result<Vec<QualityDefinitionView>, CoreError> {
        let normalized_preset = match preset.trim().to_ascii_lowercase().as_str() {
            "balanced" => "balanced",
            "compact" | "space_saver" => "compact",
            "relaxed" | "dictionarry" | "permissive" => "relaxed",
            "trash" => "trash",
            _ => {
                return Err(CoreError::validation(
                    "size limit preset must be 'balanced', 'compact', 'relaxed', or 'trash'",
                    Some("preset"),
                ));
            }
        };
        let target_media_types: Vec<&'static str> = match media_type
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(mt) => vec![parse_definition_media_type(mt)?],
            None => vec!["movie", "series"],
        };
        let batches: Vec<(&'static str, Vec<TierSizeLimit>)> = target_media_types
            .iter()
            .map(|&mt| {
                let mut tiers = preset_size_limits_for_media_type(normalized_preset, mt).tiers;
                tiers.sort_by(|a, b| a.name.cmp(&b.name));
                (mt, tiers)
            })
            .collect();

        self.db
            .write_tx_retry(|tx| {
                let batches = batches.clone();
                Box::pin(async move {
                    for (mt, tiers) in batches {
                        for tier in tiers {
                            let existing_pref = quality_definitions::Entity::find()
                                .filter(quality_definitions::Column::MediaType.eq(mt))
                                .filter(quality_definitions::Column::QualityName.eq(&tier.name))
                                .one(tx)
                                .await?
                                .and_then(|e| e.preferred_mb_per_min);
                            let clamped_pref = tier
                                .preferred_mb_per_min
                                .or(existing_pref)
                                .filter(|v| v.is_finite())
                                .map(|v| {
                                    let lower_clamped = v.max(tier.min_mb_per_min);
                                    tier.max_mb_per_min
                                        .map_or(lower_clamped, |max| lower_clamped.min(max))
                                });
                            let model = quality_definitions::ActiveModel {
                                media_type: Set(mt.to_string()),
                                quality_name: Set(tier.name.clone()),
                                title: Set(tier.name),
                                min_mb_per_min: Set(tier.min_mb_per_min),
                                max_mb_per_min: Set(tier.max_mb_per_min),
                                preferred_mb_per_min: Set(clamped_pref),
                                ..Default::default()
                            };
                            quality_definitions::Entity::insert(model)
                                .on_conflict(
                                    sea_orm::sea_query::OnConflict::columns([
                                        quality_definitions::Column::MediaType,
                                        quality_definitions::Column::QualityName,
                                    ])
                                    .update_columns([
                                        quality_definitions::Column::MinMbPerMin,
                                        quality_definitions::Column::MaxMbPerMin,
                                        quality_definitions::Column::PreferredMbPerMin,
                                    ])
                                    .to_owned(),
                                )
                                .exec(tx)
                                .await?;
                        }
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        self.list_quality_definitions_filtered(media_type).await
    }

    pub async fn global_size_limits(&self) -> Result<GlobalSizeLimits, CoreError> {
        self.global_size_limits_for_media_type("movie").await
    }

    pub async fn global_size_limits_for_media_type(
        &self,
        media_type: &str,
    ) -> Result<GlobalSizeLimits, CoreError> {
        let effective = normalize_definition_media_type(media_type);
        let defs = self
            .list_quality_definitions_filtered(Some(effective))
            .await?;
        Ok(GlobalSizeLimits {
            preset: "custom".to_string(),
            tiers: defs
                .into_iter()
                .map(|d| TierSizeLimit {
                    name: d.quality_name,
                    min_mb_per_min: d.min_mb_per_min,
                    max_mb_per_min: d.max_mb_per_min,
                    preferred_mb_per_min: d.preferred_mb_per_min,
                })
                .collect(),
        })
    }
}

pub(super) fn model_to_definition_view(m: quality_definitions::Model) -> QualityDefinitionView {
    QualityDefinitionView {
        id: QualityDefinitionId::new(m.id),
        media_type: m.media_type,
        quality_name: m.quality_name,
        title: m.title,
        min_mb_per_min: m.min_mb_per_min,
        max_mb_per_min: m.max_mb_per_min,
        preferred_mb_per_min: m.preferred_mb_per_min,
    }
}

