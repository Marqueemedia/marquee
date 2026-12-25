//! Quality profile CRUD, domain conversion, and effective global size-limit merging.
//!
//! Owns `QualityService` profile queries/mutations (`list_profiles`, `get_profile`, `create_profile`,
//! `update_profile`, `delete_profile`, `get_effective_domain_profile`) and `profile_view_to_domain`.
//! Does *not* own custom formats (`quality::custom_formats`) or profile sync (`quality::sync`).
//! Invariants: reads use `ReadDb`; writes atomically replace tier/score children in `write_tx`,
//! invalidate the compiled ruleset cache, and enqueue cutoff recomputation.

use std::collections::{BTreeMap, HashMap};

use chrono::Utc;
use marquee_db::entities::{
    custom_formats, quality_profile_format_scores, quality_profile_items, quality_profiles,
    version_targets,
};
use marquee_db::rollups::recompute_target_rollups;
use marquee_domain::quality::{
    FormatCondition, QualityProfile, QualityTierConfig, SimpleProfileConfig,
};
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
        let global = self
            .global_size_limits_for_media_type(&profile.media_type)
            .await?;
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
                        .await
                        .map_err(|e| {
                            if crate::error::is_foreign_key_violation(&e) {
                                CoreError::Conflict(
                                    "Cannot delete quality profile because it is referenced by existing media requests"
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

    /// Non-destructively clone a Simple Lifecycle Mode profile into a new Advanced profile,
    /// translating active Simple preferences (HDR, surround, codec, incompatible video, language,
    /// junk, bad groups, preferred/avoided groups, anime Dual Audio) into real Custom Formats and
    /// `format_scores` while preserving the original Simple profile untouched.
    pub async fn clone_simple_to_advanced(
        &self,
        id: QualityProfileId,
        requested_name: Option<String>,
    ) -> Result<QualityProfileView, CoreError> {
        let existing = self.get_profile(id).await?;
        if existing.mode != ProfileMode::Simple {
            return Err(CoreError::validation(
                "Only Simple Lifecycle Mode profiles can be cloned to Advanced Mode",
                Some("mode"),
            ));
        }
        let simple_cfg = existing.simple_config.clone().unwrap_or_default();
        let bad_groups = if simple_cfg.block_known_bad_groups {
            self.active_bad_groups().await
        } else {
            Vec::new()
        };

        let translated_cfs = build_simple_translation_specs(&existing, &simple_cfg, &bad_groups);
        let cutoff_format_score = if simple_cfg
            .anime_preset
            .as_deref()
            .is_some_and(|p| p.eq_ignore_ascii_case("dual_audio"))
        {
            2000
        } else {
            0
        };

        let base_name = requested_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(128).collect::<String>())
            .unwrap_or_else(|| {
                let suffix = " (Advanced)";
                let cap = 128usize.saturating_sub(suffix.chars().count());
                format!(
                    "{}{suffix}",
                    existing.name.chars().take(cap).collect::<String>()
                )
            });

        let now = Utc::now().fixed_offset();
        let new_id = self
            .db
            .write_tx(|tx| {
                let existing = existing.clone();
                let translated_cfs = translated_cfs.clone();
                let base_name = base_name.clone();
                Box::pin(async move {
                    let all_profiles = quality_profiles::Entity::find().all(tx).await?;
                    let used_names: std::collections::HashSet<String> = all_profiles
                        .into_iter()
                        .map(|p| p.name.to_ascii_lowercase())
                        .collect();
                    let final_name = pick_unique_clone_name(&base_name, &used_names);

                    let all_cfs = custom_formats::Entity::find().all(tx).await?;
                    let mut cf_by_ext: HashMap<String, i64> = HashMap::new();
                    let mut cf_names: std::collections::HashSet<String> =
                        std::collections::HashSet::new();
                    for cf in all_cfs {
                        cf_names.insert(cf.name.to_ascii_lowercase());
                        if let Some(ext) = cf.external_id {
                            cf_by_ext.insert(ext, cf.id);
                        }
                    }

                    let mut format_scores: BTreeMap<CustomFormatId, i32> = BTreeMap::new();
                    for spec in translated_cfs {
                        let cf_id = if let Some(&existing_id) = cf_by_ext.get(&spec.external_id) {
                            existing_id
                        } else {
                            let cf_name = pick_unique_clone_name(&spec.name, &cf_names);
                            cf_names.insert(cf_name.to_ascii_lowercase());
                            let cond_json = serde_json::to_string(&spec.conditions)
                                .map_err(|e| CoreError::Internal(e.into()))?;
                            let inserted_cf = custom_formats::ActiveModel {
                                name: Set(cf_name),
                                description: Set(Some(spec.description)),
                                include_when_renaming: Set(false),
                                conditions_json: Set(cond_json),
                                source: Set("custom".to_string()),
                                external_id: Set(Some(spec.external_id.clone())),
                                created_at: Set(now),
                                updated_at: Set(now),
                                ..Default::default()
                            }
                            .insert(tx)
                            .await?;
                            cf_by_ext.insert(spec.external_id, inserted_cf.id);
                            inserted_cf.id
                        };
                        format_scores.insert(CustomFormatId::new(cf_id), spec.score);
                    }

                    let inserted = quality_profiles::ActiveModel {
                        name: Set(final_name),
                        media_type: Set(existing.media_type.as_str().to_string()),
                        language: Set(existing.language.clone()),
                        mode: Set(ProfileMode::Advanced.as_str().to_string()),
                        upgrade_allowed: Set(existing.upgrade_allowed),
                        cutoff_quality: Set(existing.cutoff_quality.clone()),
                        min_format_score: Set(0),
                        cutoff_format_score: Set(cutoff_format_score),
                        min_upgrade_increment: Set(existing.min_upgrade_increment.max(1)),
                        simple_config_json: Set(None),
                        source: Set("custom".to_string()),
                        external_id: Set(None),
                        external_slug: Set(None),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    replace_profile_children(tx, inserted.id, &existing.qualities, &format_scores)
                        .await?;
                    Ok::<_, CoreError>(QualityProfileId::new(inserted.id))
                })
            })
            .await?;

        self.invalidate_ruleset();
        self.get_profile(new_id).await
    }
}

#[derive(Clone)]
struct TranslatedCfSpec {
    external_id: String,
    name: String,
    description: String,
    conditions: Vec<FormatCondition>,
    score: i32,
}

fn escape_regex_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(
            ch,
            '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn group_list_regex(groups: &[String]) -> Option<String> {
    let escaped: Vec<String> = groups
        .iter()
        .map(|g| g.trim())
        .filter(|g| !g.is_empty())
        .map(escape_regex_literal)
        .collect();
    if escaped.is_empty() {
        None
    } else {
        Some(format!("^(?:{})$", escaped.join("|")))
    }
}

fn pick_unique_clone_name(base: &str, used_lower: &std::collections::HashSet<String>) -> String {
    if !used_lower.contains(&base.to_ascii_lowercase()) {
        return base.to_string();
    }
    for n in 2..=999 {
        let suffix = format!(" ({n})");
        let cap = 128usize.saturating_sub(suffix.chars().count());
        let candidate = format!("{}{suffix}", base.chars().take(cap).collect::<String>());
        if !used_lower.contains(&candidate.to_ascii_lowercase()) {
            return candidate;
        }
    }
    format!(
        "{}-copy",
        base.chars().take(120).collect::<String>()
    )
}

fn build_simple_translation_specs(
    profile: &QualityProfileView,
    cfg: &SimpleProfileConfig,
    bad_groups: &[String],
) -> Vec<TranslatedCfSpec> {
    let mut specs = Vec::new();
    let cond = |name: &str, ctype: &str, pattern: &str, negate: bool| FormatCondition {
        name: name.to_string(),
        condition_type: ctype.to_string(),
        pattern: pattern.to_string(),
        negate,
        required: true,
    };

    if cfg.prefer_hdr {
        specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:hdr".to_string(),
            name: "Simple: Prefer HDR".to_string(),
            description: "Translated from Simple Mode Prefer HDR toggle".to_string(),
            conditions: vec![cond("HDR Format", "hdr", r"HDR|DV|Dolby|HLG", false)],
            score: 200,
        });
    }
    if cfg.prefer_surround {
        specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:surround".to_string(),
            name: "Simple: Prefer Surround / Atmos".to_string(),
            description: "Translated from Simple Mode Prefer Surround / Atmos toggle".to_string(),
            conditions: vec![cond(
                "Surround Audio",
                "audio_codec",
                r"Atmos|TrueHD|DTS-HD|DTS:X|DDP|EAC3|DTS|AC3",
                false,
            )],
            score: 150,
        });
    }
    match cfg.codec.to_ascii_lowercase().as_str() {
        "h264" => specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:h264".to_string(),
            name: "Simple: Prefer H.264".to_string(),
            description: "Translated from Simple Mode H.264 preference".to_string(),
            conditions: vec![cond("H.264", "video_codec", r"264|AVC", false)],
            score: 150,
        }),
        "h265" => specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:h265".to_string(),
            name: "Simple: Prefer H.265 / HEVC".to_string(),
            description: "Translated from Simple Mode H.265 preference".to_string(),
            conditions: vec![cond("H.265 / HEVC", "video_codec", r"265|HEVC", false)],
            score: 150,
        }),
        "h264_only" => {
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:h264".to_string(),
                name: "Simple: Prefer H.264".to_string(),
                description: "Translated from Simple Mode H.264 only".to_string(),
                conditions: vec![cond("H.264", "video_codec", r"264|AVC", false)],
                score: 150,
            });
            specs.push(TranslatedCfSpec {
                external_id: "marquee-simple:block-non-h264".to_string(),
                name: "Simple: Block Non-H.264".to_string(),
                description: "Translated from Simple Mode H.264 only codec block".to_string(),
                conditions: vec![cond("Non-H.264", "video_codec", r"265|HEVC|AV1", false)],
                score: -10_000,
            });
        }
        _ => {}
    }
    if cfg.avoid_incompatible {
        specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:block-av1".to_string(),
            name: "Simple: Block AV1".to_string(),
            description: "Translated from Simple Mode compatibility protection".to_string(),
            conditions: vec![cond("AV1", "video_codec", r"AV1", false)],
            score: -10_000,
        });
        specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:block-dv-only".to_string(),
            name: "Simple: Block DV Without HDR10".to_string(),
            description: "Translated from Simple Mode compatibility protection".to_string(),
            conditions: vec![
                cond("Dolby Vision", "hdr", r"Dolby|DV", false),
                cond("No HDR10 Fallback", "hdr", r"HDR10", true),
            ],
            score: -10_000,
        });
    }
    match cfg.language.to_ascii_lowercase().as_str() {
        "english_prefer" => specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:english".to_string(),
            name: "Simple: Prefer English".to_string(),
            description: "Translated from Simple Mode English preference".to_string(),
            conditions: vec![cond("English", "language", "English", false)],
            score: 100,
        }),
        "english_only" => specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:not-english".to_string(),
            name: "Simple: Block Non-English".to_string(),
            description: "Translated from Simple Mode English-only rule".to_string(),
            conditions: vec![cond("Not English", "language", "English", true)],
            score: -10_000,
        }),
        "original" => specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:original-lang".to_string(),
            name: "Simple: Original Language".to_string(),
            description: "Translated from Simple Mode Original Language preference".to_string(),
            conditions: vec![cond("Original Language", "language", "Original", false)],
            score: 150,
        }),
        _ => {}
    }
    if cfg.block_junk {
        specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:block-junk".to_string(),
            name: "Simple: Block Junk (3D / Hardsub / BR-DISK)".to_string(),
            description: "Translated from Simple Mode Block Junk toggle".to_string(),
            conditions: vec![cond(
                "Junk Tokens",
                "release_title",
                r"\b(?:KORSUB|HARDSUB|HARDSUBS|HSBS|H-SBS|HALF-SBS|HALF-OU|3D-SBS|3D-OU|BR-?DISK|BDMV|BD-?25|BD-?50|BD66|BD100|DVD-?R|DVD5|DVD9|BD-ISO)\b",
                false,
            )],
            score: -10_000,
        });
    }
    if cfg.block_known_bad_groups
        && let Some(pat) = group_list_regex(bad_groups)
    {
        specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:community-bad-groups".to_string(),
            name: "Simple: Community Bad Groups".to_string(),
            description: "Translated from Simple Mode Community Bad Groups blocklist".to_string(),
            conditions: vec![cond("Bad Groups", "release_group", &pat, false)],
            score: -10_000,
        });
    }
    if let Some(pat) = group_list_regex(&cfg.avoid_groups) {
        specs.push(TranslatedCfSpec {
            external_id: format!("marquee-simple:avoid-groups:{}", profile.id.as_i64()),
            name: format!("Simple: Avoid Groups ({})", profile.name),
            description: "Translated from Simple Mode avoided release groups".to_string(),
            conditions: vec![cond("Avoided Groups", "release_group", &pat, false)],
            score: -10_000,
        });
    }
    if let Some(pat) = group_list_regex(&cfg.prefer_groups) {
        specs.push(TranslatedCfSpec {
            external_id: format!("marquee-simple:prefer-groups:{}", profile.id.as_i64()),
            name: format!("Simple: Preferred Groups ({})", profile.name),
            description: "Translated from Simple Mode favorite release groups".to_string(),
            conditions: vec![cond("Preferred Groups", "release_group", &pat, false)],
            score: 300,
        });
    }
    if cfg
        .anime_preset
        .as_deref()
        .is_some_and(|p| p.eq_ignore_ascii_case("dual_audio"))
    {
        specs.push(TranslatedCfSpec {
            external_id: "marquee-simple:anime-dual-audio".to_string(),
            name: "Simple: Anime Dual Audio".to_string(),
            description: "Translated from Simple Mode Anime Dual Audio preset".to_string(),
            conditions: vec![cond(
                "Dual Audio",
                "release_title",
                r"\bDual[\s._-]?Audio\b",
                false,
            )],
            score: 2000,
        });
    }

    specs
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
    for (idx, q) in qualities.iter().enumerate() {
        quality_profile_items::ActiveModel {
            quality_profile_id: Set(profile_id),
            position: Set(i32::try_from(idx).unwrap_or(i32::MAX)),
            quality_name: Set(q.name.clone()),
            group_name: Set(q.group.clone()),
            allowed: Set(q.allowed),
            min_mb_per_min: Set(q.min_mb_per_min),
            max_mb_per_min: Set(q.max_mb_per_min),
            preferred_mb_per_min: Set(q.preferred_mb_per_min),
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
                    prefer_hdr: true,
                    prefer_surround: true,
                    codec: "h265".to_string(),
                    avoid_incompatible: true,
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
