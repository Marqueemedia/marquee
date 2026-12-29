//! Quality profile loading helper for transactional rollup recomputation.
//!
//! Owns `load_domain_quality_profile_in_tx` and `load_bad_groups_in_tx`. Does *not* own rollup
//! scoring (`rollups::scoring`) or rollup orchestration (`rollups::mod`).
//! Invariant: only profiles with `mode == "simple"` receive `simple_config` so switching a
//! profile to `advanced` never leaks stale simple rules into cutoff or upgrade checks.

use std::collections::BTreeMap;

use sea_orm::{ColumnTrait, DatabaseTransaction, DbErr, EntityTrait, QueryFilter, QueryOrder};

use marquee_domain::quality::{
    BadGroupsFeed, QualityProfile, QualityTierConfig, SimpleProfileConfig,
};
use marquee_domain::{CustomFormatId, QualityProfileId};

use crate::entities::{
    quality_profile_format_scores, quality_profile_items, quality_profiles, settings,
};

const CONFIG_KEY_BAD_GROUPS_FEED: &str = "quality.bad_groups_feed";
const CONFIG_KEY_AUTOMATION: &str = "settings.automation";

pub(super) async fn load_bad_groups_in_tx(tx: &DatabaseTransaction) -> Result<Vec<String>, DbErr> {
    if let Some(auto_row) = settings::Entity::find_by_id(CONFIG_KEY_AUTOMATION)
        .one(tx)
        .await?
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&auto_row.value_text)
        && val
            .get("bad_groups_enabled")
            .and_then(serde_json::Value::as_bool)
            == Some(false)
    {
        return Ok(Vec::new());
    }
    let row = settings::Entity::find_by_id(CONFIG_KEY_BAD_GROUPS_FEED)
        .one(tx)
        .await?;
    if let Some(row) = row {
        match serde_json::from_str::<BadGroupsFeed>(&row.value_text) {
            Ok(feed) if !feed.groups.is_empty() => return Ok(feed.groups),
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "invalid quality.bad_groups_feed JSON; falling back to built-in list"
                );
            }
        }
    }
    Ok(BadGroupsFeed::default().groups)
}

/// Load a complete domain [`QualityProfile`] inside an active database transaction.
///
/// Only profiles with `mode == "simple"` receive `simple_config` so switching a profile
/// from `simple` to `advanced` never leaks stale simple rules during cutoff or upgrade checks.
pub async fn load_domain_quality_profile_in_tx(
    tx: &DatabaseTransaction,
    profile_id: QualityProfileId,
) -> Result<Option<QualityProfile>, DbErr> {
    let Some(row) = quality_profiles::Entity::find_by_id(profile_id.as_i64())
        .one(tx)
        .await?
    else {
        return Ok(None);
    };

    let items = quality_profile_items::Entity::find()
        .filter(quality_profile_items::Column::QualityProfileId.eq(row.id))
        .order_by_asc(quality_profile_items::Column::Position)
        .all(tx)
        .await?;
    let scores = quality_profile_format_scores::Entity::find()
        .filter(quality_profile_format_scores::Column::QualityProfileId.eq(row.id))
        .all(tx)
        .await?;

    let qualities = items
        .into_iter()
        .map(|item| QualityTierConfig {
            name: item.quality_name,
            allowed: item.allowed,
            min_mb_per_min: item.min_mb_per_min,
            max_mb_per_min: item.max_mb_per_min,
            preferred_mb_per_min: item.preferred_mb_per_min,
            group: item.group_name,
        })
        .collect();

    let mut format_scores = BTreeMap::new();
    for score in scores {
        format_scores.insert(CustomFormatId::new(score.custom_format_id), score.score);
    }

    let simple_config = if row.mode.eq_ignore_ascii_case("simple") {
        let cfg = match row.simple_config_json.as_deref() {
            Some(raw) if !raw.trim().is_empty() => {
                match serde_json::from_str::<SimpleProfileConfig>(raw) {
                    Ok(parsed) => parsed,
                    Err(err) => {
                        tracing::warn!(
                            profile_id = row.id,
                            error = %err,
                            "invalid simple_config_json on quality profile; falling back to default"
                        );
                        SimpleProfileConfig::default()
                    }
                }
            }
            _ => SimpleProfileConfig::default(),
        };
        Some(cfg)
    } else {
        None
    };

    let profile = QualityProfile {
        id: QualityProfileId::new(row.id),
        name: row.name,
        media_type: row.media_type,
        language: row.language,
        upgrade_allowed: row.upgrade_allowed,
        cutoff_quality: row.cutoff_quality,
        min_format_score: row.min_format_score,
        cutoff_format_score: row.cutoff_format_score,
        min_upgrade_increment: row.min_upgrade_increment,
        qualities,
        format_scores,
        source: row.source,
        external_id: row.external_id,
        simple_config,
    };
    let resolved = if profile
        .simple_config
        .as_ref()
        .is_some_and(|c| c.enabled && !c.size_strategy.trim().eq_ignore_ascii_case("inherit"))
    {
        let empty_global = marquee_domain::quality::GlobalSizeLimits {
            preset: String::new(),
            tiers: Vec::new(),
        };
        profile.with_resolved_size_limits(&empty_global)
    } else {
        profile
    };
    Ok(Some(resolved))
}
