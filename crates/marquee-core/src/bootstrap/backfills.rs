//! One-time idempotent data backfills executed during `bootstrap_defaults`.
//!
//! Owns `backfill_personal_lists_permission_tx`, `backfill_simple_profile_groups_tx`, and
//! `backfill_series_target_rollups_tx`, each guarded by a sentinel row in `settings`.
//! Does *not* own role/schedule seeding (`bootstrap::mod`) or quality presets (`bootstrap::quality`).

use std::collections::HashMap;

use anyhow::Result;
use chrono::Utc;
use marquee_db::entities::{
    media_items, quality_profile_items, quality_profiles, role_permissions, roles, settings,
    version_targets,
};
use marquee_db::rollups::{load_domain_quality_profile_in_tx, recompute_target_rollups_with_options};
use marquee_domain::permissions::{ROLE_MODERATOR, ROLE_REQUESTER, ROLE_USER};
use marquee_domain::quality::{
    CompiledRuleset, SimpleProfileConfig, derive_default_label_from_profile_name, is_remux_tier,
    simple::simple_catalog, simple_stage_group_for_profile,
};
use marquee_domain::{QualityProfileId, VersionTargetId};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, Set,
    sea_query::{Expr, ExprTrait, OnConflict, Query},
};

const KEY_SIMPLE_STAGE_GROUPS_BACKFILLED: &str = "quality.simple_stage_groups_v2_backfilled";
const KEY_SIMPLE_DEFAULT_LABELS_BACKFILLED: &str = "quality.simple_default_labels_v1_backfilled";
const KEY_SERIES_ROLLUPS_V2_BACKFILLED: &str = "catalog.series_rollups_v2_backfilled";
pub const KEY_PERSONAL_LISTS_PERM_BACKFILLED: &str = "iam.personal_lists_perm_v1_backfilled";

pub(super) async fn backfill_personal_lists_permission_tx(
    tx: &DatabaseTransaction,
) -> Result<()> {
    if settings::Entity::find_by_id(KEY_PERSONAL_LISTS_PERM_BACKFILLED)
        .one(tx)
        .await?
        .is_some()
    {
        return Ok(());
    }
    let role_rows = roles::Entity::find()
        .filter(roles::Column::Name.is_in([ROLE_MODERATOR, ROLE_USER, ROLE_REQUESTER]))
        .all(tx)
        .await?;
    for role in role_rows {
        role_permissions::Entity::insert(role_permissions::ActiveModel {
            role_id: Set(role.id),
            permission: Set("lists.personal".to_string()),
        })
        .on_conflict(
            OnConflict::columns([
                role_permissions::Column::RoleId,
                role_permissions::Column::Permission,
            ])
            .do_nothing()
            .to_owned(),
        )
        .exec_without_returning(tx)
        .await?;
    }
    settings::Entity::insert(settings::ActiveModel {
        key: Set(KEY_PERSONAL_LISTS_PERM_BACKFILLED.to_string()),
        schema_version: Set(1),
        value_text: Set("true".to_string()),
        encrypted: Set(false),
        updated_at: Set(Utc::now().fixed_offset()),
    })
    .on_conflict_do_nothing()
    .exec_without_returning(tx)
    .await?;
    Ok(())
}

/// One-time idempotent backfill that assigns canonical Simple stage groups and propagates
/// `allowed = true` across sibling tiers within each enabled Simple stage.
pub(super) async fn backfill_simple_profile_groups_tx(tx: &DatabaseTransaction) -> Result<()> {
    if settings::Entity::find_by_id(KEY_SIMPLE_STAGE_GROUPS_BACKFILLED)
        .one(tx)
        .await?
        .is_some()
    {
        return Ok(());
    }

    let simple_profiles = quality_profiles::Entity::find()
        .filter(quality_profiles::Column::Mode.eq("simple"))
        .all(tx)
        .await?;

    let empty_ruleset = CompiledRuleset::default();
    for prof in simple_profiles {
        let simple_cfg = match prof.simple_config_json.as_deref().map(str::trim) {
            Some(raw) if !raw.is_empty() => match serde_json::from_str::<SimpleProfileConfig>(raw) {
                Ok(parsed) => Some(parsed),
                Err(err) => {
                    tracing::warn!(
                        profile_id = prof.id,
                        error = %err,
                        "skipping simple profile group backfill due to unreadable simple_config_json"
                    );
                    continue;
                }
            },
            _ => None,
        };
        let include_remux = simple_cfg.as_ref().is_some_and(|c| c.include_remux);
        let items = quality_profile_items::Entity::find()
            .filter(quality_profile_items::Column::QualityProfileId.eq(prof.id))
            .all(tx)
            .await?;

        let allowed_groups: Vec<String> = items
            .iter()
            .filter(|item| item.allowed)
            .filter_map(|item| {
                simple_stage_group_for_profile(
                    &prof.media_type,
                    simple_cfg.as_ref(),
                    &item.quality_name,
                )
            })
            .map(str::to_ascii_lowercase)
            .collect();

        for item in items {
            let expected_group = simple_stage_group_for_profile(
                &prof.media_type,
                simple_cfg.as_ref(),
                &item.quality_name,
            )
            .map(str::to_string);
            let sibling_allowed = (!is_remux_tier(&item.quality_name) || include_remux)
                && expected_group
                    .as_deref()
                    .is_some_and(|g| allowed_groups.iter().any(|ag| ag == &g.to_ascii_lowercase()));
            let expected_allowed = item.allowed || sibling_allowed;

            if item.group_name != expected_group || item.allowed != expected_allowed {
                let mut active: quality_profile_items::ActiveModel = item.into();
                active.group_name = Set(expected_group);
                active.allowed = Set(expected_allowed);
                active.update(tx).await?;
            }
        }

        if let Some(domain_prof) =
            load_domain_quality_profile_in_tx(tx, QualityProfileId::new(prof.id)).await?
        {
            let targets = version_targets::Entity::find()
                .filter(version_targets::Column::QualityProfileId.eq(prof.id))
                .all(tx)
                .await?;
            for target in targets {
                recompute_target_rollups_with_options(
                    tx,
                    VersionTargetId::new(target.id),
                    Some(&domain_prof),
                    Some(&empty_ruleset),
                    true,
                )
                .await?;
            }
        }
    }

    settings::Entity::insert(settings::ActiveModel {
        key: Set(KEY_SIMPLE_STAGE_GROUPS_BACKFILLED.to_string()),
        schema_version: Set(1),
        value_text: Set("true".to_string()),
        encrypted: Set(false),
        updated_at: Set(Utc::now().fixed_offset()),
    })
    .on_conflict_do_nothing()
    .exec(tx)
    .await?;

    Ok(())
}

/// One-time idempotent startup repair for series/anime `version_targets` whose `cutoff_met`
/// stayed `false` from older builds (e.g. Future/Latest presets monitoring only an upcoming
/// season while aired files on disk already meet cutoff, skipped by ETag 304 refreshes).
pub(super) async fn backfill_series_target_rollups_tx(tx: &DatabaseTransaction) -> Result<()> {
    if settings::Entity::find_by_id(KEY_SERIES_ROLLUPS_V2_BACKFILLED)
        .one(tx)
        .await?
        .is_some()
    {
        return Ok(());
    }

    let mut series_items_sub = Query::select();
    series_items_sub
        .column(media_items::Column::Id)
        .from(media_items::Entity)
        .and_where(Expr::col(media_items::Column::MediaType).ne("movie"));

    let candidates = version_targets::Entity::find()
        .filter(version_targets::Column::MediaItemId.in_subquery(series_items_sub))
        .filter(version_targets::Column::FileCount.gt(0))
        .filter(version_targets::Column::CutoffMet.eq(false))
        .filter(version_targets::Column::MissingMonitoredCount.eq(0))
        .all(tx)
        .await?;

    if !candidates.is_empty() {
        let ruleset = crate::quality::load_compiled_ruleset_from_db(tx).await?;
        let mut profiles_cache: HashMap<i64, Option<marquee_domain::quality::QualityProfile>> =
            HashMap::new();
        for target in candidates {
            let profile_opt = if let Some(pid) = target.quality_profile_id {
                if let std::collections::hash_map::Entry::Vacant(e) = profiles_cache.entry(pid) {
                    let loaded =
                        load_domain_quality_profile_in_tx(tx, QualityProfileId::new(pid)).await?;
                    e.insert(loaded);
                }
                profiles_cache.get(&pid).and_then(|o| o.as_ref())
            } else {
                None
            };
            recompute_target_rollups_with_options(
                tx,
                VersionTargetId::new(target.id),
                profile_opt,
                Some(&ruleset),
                false,
            )
            .await?;
        }
    }

    settings::Entity::insert(settings::ActiveModel {
        key: Set(KEY_SERIES_ROLLUPS_V2_BACKFILLED.to_string()),
        schema_version: Set(1),
        value_text: Set("true".to_string()),
        encrypted: Set(false),
        updated_at: Set(Utc::now().fixed_offset()),
    })
    .on_conflict_do_nothing()
    .exec(tx)
    .await?;

    Ok(())
}

/// One-time idempotent backfill assigning `default_label` to existing Simple Lifecycle Mode
/// profiles where `default_label IS NULL`. Never overwrites non-null labels or Advanced profiles.
pub(super) async fn backfill_simple_profile_default_labels_tx(
    tx: &DatabaseTransaction,
) -> Result<()> {
    if settings::Entity::find_by_id(KEY_SIMPLE_DEFAULT_LABELS_BACKFILLED)
        .one(tx)
        .await?
        .is_some()
    {
        return Ok(());
    }

    let simple_profiles = quality_profiles::Entity::find()
        .filter(quality_profiles::Column::Mode.eq("simple"))
        .filter(quality_profiles::Column::DefaultLabel.is_null())
        .all(tx)
        .await?;

    let cat = simple_catalog();
    let now = Utc::now().fixed_offset();
    for prof in simple_profiles {
        let prof_name = prof.name.trim();
        let from_ext = prof.external_id.as_deref().and_then(|ext| {
            if let Some(anime_id) = ext.strip_prefix("simple:anime-") {
                cat.anime_presets
                    .iter()
                    .find(|p| {
                        p.id.eq_ignore_ascii_case(anime_id)
                            && p.name.eq_ignore_ascii_case(prof_name)
                    })
                    .and_then(|p| p.default_label.clone())
            } else if let Some(preset_id) = ext.strip_prefix("simple:") {
                let matches_preset = cat
                    .movie_presets
                    .iter()
                    .chain(cat.tv_presets.iter())
                    .find(|p| p.id.eq_ignore_ascii_case(preset_id));
                let name_matches = matches_preset
                    .is_some_and(|p| p.label.eq_ignore_ascii_case(prof_name))
                    || cat.quick_fill_templates.iter().any(|t| {
                        t.preset.eq_ignore_ascii_case(preset_id)
                            && t.name.eq_ignore_ascii_case(prof_name)
                    });
                if name_matches {
                    matches_preset.and_then(|p| p.default_label.clone())
                } else {
                    None
                }
            } else {
                None
            }
        });
        let from_template = cat
            .quick_fill_templates
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(prof_name))
            .and_then(|t| t.default_label.clone());
        let resolved = from_ext
            .or(from_template)
            .or_else(|| derive_default_label_from_profile_name(&prof.name));

        if let Some(label) = resolved {
            let mut active: quality_profiles::ActiveModel = prof.into();
            active.default_label = Set(Some(label));
            active.updated_at = Set(now);
            active.update(tx).await?;
        }
    }

    settings::Entity::insert(settings::ActiveModel {
        key: Set(KEY_SIMPLE_DEFAULT_LABELS_BACKFILLED.to_string()),
        schema_version: Set(1),
        value_text: Set("true".to_string()),
        encrypted: Set(false),
        updated_at: Set(now),
    })
    .on_conflict_do_nothing()
    .exec(tx)
    .await?;

    Ok(())
}
