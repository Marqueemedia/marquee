//! Built-in quality definitions, starter profiles, Anime presets, and Simple stage-group repair.
//!
//! Owns `seed_quality_definitions_tx`, `seed_builtin_quality_tx`, `seed_anime_profiles_if_needed`,
//! and `repair_simple_profile_stage_groups_tx`. Does *not* own role/schedule seeding
//! (`bootstrap::mod`) or one-time rollups/RBAC backfills (`bootstrap::backfills`).
//! Invariants: `repair_simple_profile_stage_groups_tx` batch-loads all simple profile items in
//! a single query to avoid startup N+1 round trips and never modifies user `allowed` flags.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use chrono::Utc;
use marquee_db::entities::{
    custom_formats, quality_definitions, quality_profile_format_scores, quality_profile_items,
    quality_profiles, settings, version_targets,
};
use marquee_db::pools::DbPools;
use marquee_db::rollups::{load_domain_quality_profile_in_tx, recompute_target_rollups_with_options};
use marquee_domain::quality::{
    CANONICAL_QUALITIES, CompiledRuleset, FormatCondition, SimpleProfileConfig,
    anime_simple_presets, derive_default_label_from_profile_name, is_remux_tier,
    simple::simple_catalog, simple_stage_group_for_profile,
};
use marquee_domain::{QualityProfileId, VersionTargetId};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, Set,
    sea_query::OnConflict,
};

use super::acquire_postgres_seed_lock;

const KEY_BUILTIN_QUALITY_SEEDED: &str = "quality.builtin_defaults_seeded";
const KEY_ANIME_QUALITY_SEEDED: &str = "quality.anime_defaults_seeded";

pub(super) async fn seed_builtin_quality_tx(tx: &DatabaseTransaction) -> Result<()> {
    if settings::Entity::find_by_id(KEY_BUILTIN_QUALITY_SEEDED)
        .one(tx)
        .await?
        .is_some()
    {
        return Ok(());
    }

    let now = Utc::now().fixed_offset();

    let cf_specs: &[(&str, &str, Vec<FormatCondition>)] = &[
        (
            "Dolby Vision + HDR10",
            "Prefers Dolby Vision releases with an HDR10 fallback layer for broad playback compatibility.",
            vec![FormatCondition {
                name: "DV HDR10".to_string(),
                condition_type: "hdr".to_string(),
                pattern: "DV HDR10".to_string(),
                negate: false,
                required: true,
            }],
        ),
        (
            "TrueHD Atmos",
            "Lossless Dolby TrueHD with Atmos object audio.",
            vec![FormatCondition {
                name: "TrueHD Atmos".to_string(),
                condition_type: "audio_codec".to_string(),
                pattern: "TrueHD Atmos".to_string(),
                negate: false,
                required: true,
            }],
        ),
        (
            "HDR10+",
            "Dynamic HDR10+ metadata.",
            vec![FormatCondition {
                name: "HDR10+".to_string(),
                condition_type: "hdr".to_string(),
                pattern: r"HDR10\+".to_string(),
                negate: false,
                required: true,
            }],
        ),
        (
            "LQ / Cam / Telesync",
            "Rejects low-quality cam, telesync, and screener releases.",
            vec![FormatCondition {
                name: "Cam or TS".to_string(),
                condition_type: "release_title".to_string(),
                pattern: r"\b(HDCAM|CAM|TS|TELESYNC|TELECINE|HDTS|WORKPRINT|SCREENER|SCR)\b"
                    .to_string(),
                negate: false,
                required: true,
            }],
        ),
        (
            "3D",
            "Rejects 3D SBS/HOU releases.",
            vec![FormatCondition {
                name: "3D Release".to_string(),
                condition_type: "release_title".to_string(),
                pattern: r"\b(3D|HSBS|SBS|HOU)\b".to_string(),
                negate: false,
                required: true,
            }],
        ),
    ];

    let mut cf_ids: BTreeMap<&'static str, i64> = BTreeMap::new();
    for (name, desc, conditions) in cf_specs {
        let slug = name.to_ascii_lowercase().replace(' ', "-");
        let inserted = custom_formats::Entity::insert(custom_formats::ActiveModel {
            name: Set((*name).to_string()),
            description: Set(Some((*desc).to_string())),
            include_when_renaming: Set(false),
            conditions_json: Set(serde_json::to_string(conditions)?),
            source: Set("builtin".to_string()),
            external_id: Set(Some(format!("builtin:{slug}"))),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        })
        .on_conflict(
            OnConflict::column(custom_formats::Column::Name)
                .do_nothing()
                .to_owned(),
        )
        .exec_with_returning_keys(tx)
        .await?;

        let cf_id = if let Some(id) = inserted.into_iter().next() {
            id
        } else if let Some(row) = custom_formats::Entity::find()
            .filter(custom_formats::Column::Name.eq(*name))
            .one(tx)
            .await?
        {
            row.id
        } else {
            continue;
        };
        cf_ids.insert(*name, cf_id);
    }

    // Fresh installs seed Simple-first starter profiles only; the 5 built-in Custom Formats remain
    // available for users who opt into Advanced Mode or Community Sync.
    let _ = cf_ids;
    let simple_specs: &[(&str, &str, &str, &str, &[&str])] = &[
        (
            "Movies — 1080p",
            "movie",
            "movie_1080p",
            "Bluray-1080p",
            &["Bluray-1080p", "WEBDL-1080p", "WEBRip-1080p"],
        ),
        (
            "Movies — 4K HDR",
            "movie",
            "movie_4k_living",
            "Bluray-2160p",
            &["Bluray-2160p", "WEBDL-2160p", "WEBRip-2160p", "WEBDL-1080p", "WEBRip-1080p"],
        ),
        (
            "Watch ASAP (Movies)",
            "movie",
            "movie_asap",
            "WEBDL-1080p",
            &[
                "WEBDL-1080p",
                "WEBRip-1080p",
                "Bluray-720p",
                "WEBDL-720p",
                "WEBRip-720p",
                "HDTV-720p",
                "SD",
                "Telesync",
                "CAM",
            ],
        ),
        (
            "TV — Weekly 1080p",
            "series",
            "tv_1080p_stream",
            "WEBDL-1080p",
            &["WEBDL-1080p", "WEBRip-1080p", "WEBDL-720p", "WEBRip-720p"],
        ),
        (
            "TV — Daily & Broadcast",
            "series",
            "tv_daily",
            "WEBDL-1080p",
            &[
                "WEBDL-1080p",
                "WEBRip-1080p",
                "Bluray-720p",
                "WEBDL-720p",
                "WEBRip-720p",
                "HDTV-1080p",
                "HDTV-720p",
            ],
        ),
    ];

    let cat = simple_catalog();
    for &(name, media_type, preset_id, cutoff, allowed) in simple_specs {
        let cfg = SimpleProfileConfig::for_starter_preset(preset_id).unwrap_or_default();
        let cfg_json = serde_json::to_string(&cfg)?;
        let default_label = cat
            .movie_presets
            .iter()
            .chain(cat.tv_presets.iter())
            .find(|p| p.id.eq_ignore_ascii_case(preset_id))
            .and_then(|p| p.default_label.clone())
            .or_else(|| derive_default_label_from_profile_name(name));
        insert_seeded_profile_tx(
            tx,
            name,
            default_label.as_deref(),
            media_type,
            "simple",
            cutoff,
            0,
            allowed,
            &[],
            Some(cfg_json),
            "simple",
            &format!("simple:{preset_id}"),
            now,
        )
        .await?;
    }

    settings::Entity::insert(settings::ActiveModel {
        key: Set(KEY_BUILTIN_QUALITY_SEEDED.to_string()),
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

/// One-time idempotent seed of curated Anime Simple Lifecycle profiles,
/// triggered automatically when the first `anime` library is created.
pub async fn seed_anime_profiles_if_needed(pools: &DbPools) -> Result<()> {
    seed_anime_profiles_inner(pools, false).await
}

/// Explicit idempotent seed of recommended Anime Simple Lifecycle profiles invoked by the
/// 1-click *"Enable Recommended Anime Profiles"* CTA (`POST /api/v1/quality/profiles/seed-anime`).
/// Re-inserts any missing recommended Anime presets even if `KEY_ANIME_QUALITY_SEEDED` was set
/// earlier (e.g. after a user deleted presets or upgraded from an earlier RC).
pub async fn seed_recommended_anime_profiles(pools: &DbPools) -> Result<()> {
    seed_anime_profiles_inner(pools, true).await
}

async fn seed_anime_profiles_inner(pools: &DbPools, force_reseed_missing: bool) -> Result<()> {
    pools
        .write_tx_retry(|tx| {
            Box::pin(async move {
                acquire_postgres_seed_lock(tx).await?;
                if !force_reseed_missing
                    && settings::Entity::find_by_id(KEY_ANIME_QUALITY_SEEDED)
                        .one(tx)
                        .await?
                        .is_some()
                {
                    return Ok::<(), anyhow::Error>(());
                }

                let now = Utc::now().fixed_offset();
                for preset in anime_simple_presets() {
                    let allowed: &[&str] = match preset.id {
                        "subbed_fast" => &["WEBDL-1080p", "WEBRip-1080p", "WEBDL-720p"],
                        "dual_audio" | "dub_only" => {
                            &["Bluray-1080p", "WEBDL-1080p", "WEBRip-1080p"]
                        }
                        _ => &["Remux-1080p", "Bluray-1080p", "WEBDL-1080p"],
                    };
                    let cfg_json = serde_json::to_string(&preset.config)?;
                    let default_label = preset
                        .default_label
                        .map(str::to_string)
                        .or_else(|| derive_default_label_from_profile_name(preset.name));
                    insert_seeded_profile_tx(
                        tx,
                        preset.name,
                        default_label.as_deref(),
                        "anime",
                        "simple",
                        preset.recommended_cutoff,
                        0,
                        allowed,
                        &[],
                        Some(cfg_json),
                        "simple",
                        &format!("simple:anime-{}", preset.id),
                        now,
                    )
                    .await?;
                }

                settings::Entity::insert(settings::ActiveModel {
                    key: Set(KEY_ANIME_QUALITY_SEEDED.to_string()),
                    schema_version: Set(1),
                    value_text: Set("true".to_string()),
                    encrypted: Set(false),
                    updated_at: Set(now),
                })
                .on_conflict_do_nothing()
                .exec(tx)
                .await?;

                Ok(())
            })
        })
        .await
}

#[allow(clippy::too_many_arguments)]
async fn insert_seeded_profile_tx(
    tx: &DatabaseTransaction,
    name: &str,
    default_label: Option<&str>,
    media_type: &str,
    mode: &str,
    cutoff_quality: &str,
    cutoff_format_score: i32,
    allowed_tiers: &[&str],
    format_scores: &[(i64, i32)],
    simple_config_json: Option<String>,
    source: &str,
    external_id: &str,
    now: chrono::DateTime<chrono::FixedOffset>,
) -> Result<()> {
    let already_exists = quality_profiles::Entity::find()
        .filter(
            sea_orm::Condition::any()
                .add(quality_profiles::Column::Name.eq(name))
                .add(quality_profiles::Column::ExternalId.eq(external_id)),
        )
        .one(tx)
        .await?
        .is_some();
    if already_exists {
        return Ok(());
    }

    let is_simple = mode.eq_ignore_ascii_case("simple");
    let parsed_simple_cfg: Option<SimpleProfileConfig> = if is_simple {
        simple_config_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<SimpleProfileConfig>(raw).ok())
    } else {
        None
    };
    let inserted = quality_profiles::Entity::insert(quality_profiles::ActiveModel {
        name: Set(name.to_string()),
        default_label: Set(default_label.map(str::to_string)),
        media_type: Set(media_type.to_string()),
        language: Set("any".to_string()),
        mode: Set(mode.to_string()),
        upgrade_allowed: Set(true),
        cutoff_quality: Set(cutoff_quality.to_string()),
        min_format_score: Set(0),
        cutoff_format_score: Set(cutoff_format_score),
        min_upgrade_increment: Set(1),
        simple_config_json: Set(simple_config_json),
        source: Set(source.to_string()),
        external_id: Set(Some(external_id.to_string())),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    })
    .on_conflict(
        OnConflict::column(quality_profiles::Column::Name)
            .do_nothing()
            .to_owned(),
    )
    .exec_with_returning_keys(tx)
    .await?;

    let Some(profile_id) = inserted.into_iter().next() else {
        return Ok(());
    };

    let include_remux = parsed_simple_cfg
        .as_ref()
        .is_some_and(|c| c.include_remux);
    let allowed_simple_groups: HashSet<String> = if is_simple {
        allowed_tiers
            .iter()
            .filter_map(|&qname| {
                simple_stage_group_for_profile(media_type, parsed_simple_cfg.as_ref(), qname)
            })
            .map(str::to_ascii_lowercase)
            .collect()
    } else {
        HashSet::new()
    };

    let items: Vec<quality_profile_items::ActiveModel> = CANONICAL_QUALITIES
        .iter()
        .enumerate()
        .map(|(pos, &qname)| {
            let group_name = if is_simple {
                simple_stage_group_for_profile(media_type, parsed_simple_cfg.as_ref(), qname)
                    .map(str::to_string)
            } else {
                None
            };
            // Never force-enable lossless Remux siblings unless explicitly listed or opted in.
            let sibling_allowed = (!is_remux_tier(qname) || include_remux)
                && group_name
                    .as_deref()
                    .is_some_and(|g| allowed_simple_groups.contains(&g.to_ascii_lowercase()));
            let allowed = allowed_tiers.contains(&qname) || sibling_allowed;
            quality_profile_items::ActiveModel {
                quality_profile_id: Set(profile_id),
                position: Set(pos as i32),
                quality_name: Set(qname.to_string()),
                group_name: Set(group_name),
                allowed: Set(allowed),
                min_mb_per_min: Set(None),
                max_mb_per_min: Set(None),
                preferred_mb_per_min: Set(None),
                ..Default::default()
            }
        })
        .collect();
    if !items.is_empty() {
        quality_profile_items::Entity::insert_many(items)
            .exec(tx)
            .await?;
    }

    let scores: Vec<quality_profile_format_scores::ActiveModel> = format_scores
        .iter()
        .map(|&(cf_id, score)| quality_profile_format_scores::ActiveModel {
            quality_profile_id: Set(profile_id),
            custom_format_id: Set(cf_id),
            score: Set(score),
        })
        .collect();
    if !scores.is_empty() {
        quality_profile_format_scores::Entity::insert_many(scores)
            .exec(tx)
            .await?;
    }

    Ok(())
}

pub(super) async fn seed_quality_definitions_tx(tx: &DatabaseTransaction) -> Result<()> {
    let existing: HashSet<(String, String)> = quality_definitions::Entity::find()
        .all(tx)
        .await?
        .into_iter()
        .map(|d| (d.media_type, d.quality_name))
        .collect();

    for media_type in ["movie", "series"] {
        let default_defs =
            marquee_domain::quality::preset_size_limits_for_media_type("trash", media_type);
        for tier in default_defs.tiers {
            if existing.contains(&(media_type.to_string(), tier.name.clone())) {
                continue;
            }
            let model = quality_definitions::ActiveModel {
                media_type: Set(media_type.to_string()),
                quality_name: Set(tier.name.clone()),
                title: Set(tier.name),
                min_mb_per_min: Set(tier.min_mb_per_min),
                max_mb_per_min: Set(tier.max_mb_per_min),
                preferred_mb_per_min: Set(tier.preferred_mb_per_min),
                ..Default::default()
            };
            quality_definitions::Entity::insert(model)
                .on_conflict(
                    OnConflict::columns([
                        quality_definitions::Column::MediaType,
                        quality_definitions::Column::QualityName,
                    ])
                    .do_nothing()
                    .to_owned(),
                )
                .exec_without_returning(tx)
                .await?;
        }
    }
    Ok(())
}

/// Idempotent startup repair that keeps `group_name` on `mode = 'simple'` quality profiles
/// aligned with `simple_stage_group_for_profile` without ever modifying user `allowed` flags.
/// Batch-loads profile items in a single query to avoid N+1 round trips on every boot.
pub(super) async fn repair_simple_profile_stage_groups_tx(tx: &DatabaseTransaction) -> Result<()> {
    let simple_profiles = quality_profiles::Entity::find()
        .filter(quality_profiles::Column::Mode.eq("simple"))
        .all(tx)
        .await?;
    if simple_profiles.is_empty() {
        return Ok(());
    }

    let profile_ids: Vec<i64> = simple_profiles.iter().map(|p| p.id).collect();
    let mut profile_meta: HashMap<i64, (String, Option<SimpleProfileConfig>)> = HashMap::new();
    for p in simple_profiles {
        let cfg = match p.simple_config_json.as_deref().map(str::trim) {
            Some(raw) if !raw.is_empty() => match serde_json::from_str::<SimpleProfileConfig>(raw) {
                Ok(parsed) => Some(parsed),
                Err(err) => {
                    tracing::warn!(
                        profile_id = p.id,
                        error = %err,
                        "skipping simple profile stage-group repair due to unreadable simple_config_json"
                    );
                    continue;
                }
            },
            _ => None,
        };
        profile_meta.insert(p.id, (p.media_type, cfg));
    }
    let all_items = quality_profile_items::Entity::find()
        .filter(quality_profile_items::Column::QualityProfileId.is_in(profile_ids))
        .all(tx)
        .await?;

    let mut changed_profile_ids: HashSet<i64> = HashSet::new();
    for item in all_items {
        let Some((media_type, simple_cfg)) = profile_meta.get(&item.quality_profile_id) else {
            continue;
        };
        let expected_group =
            simple_stage_group_for_profile(media_type, simple_cfg.as_ref(), &item.quality_name)
                .map(str::to_string);
        if item.group_name != expected_group {
            let pid = item.quality_profile_id;
            let mut active: quality_profile_items::ActiveModel = item.into();
            active.group_name = Set(expected_group);
            active.update(tx).await?;
            changed_profile_ids.insert(pid);
        }
    }

    if changed_profile_ids.is_empty() {
        return Ok(());
    }

    let empty_ruleset = CompiledRuleset::default();
    for pid in changed_profile_ids {
        if let Some(domain_prof) =
            load_domain_quality_profile_in_tx(tx, QualityProfileId::new(pid)).await?
        {
            let targets = version_targets::Entity::find()
                .filter(version_targets::Column::QualityProfileId.eq(pid))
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

    Ok(())
}
