use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use chrono::{Duration, Utc};
use marquee_domain::permissions::{
    ALL_PERMISSIONS, ROLE_ADMIN, ROLE_MODERATOR, ROLE_REQUESTER, ROLE_USER, ROLE_VIEWER,
};
use marquee_domain::quality::{
    CANONICAL_QUALITIES, CompiledRuleset, FormatCondition, SimpleProfileConfig,
    anime_simple_presets, simple_stage_group_for_tier,
};
use marquee_domain::{QualityProfileId, VersionTargetId};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseBackend, DatabaseTransaction,
    EntityTrait, PaginatorTrait, QueryFilter, Set, Statement, sea_query::OnConflict,
};

use crate::entities::{
    custom_formats, delay_profiles, job_schedules, quality_definitions,
    quality_profile_format_scores, quality_profile_items, quality_profiles, role_permissions,
    roles, settings, version_targets,
};
use crate::pools::DbPools;
use crate::rollups::{load_domain_quality_profile_in_tx, recompute_target_rollups_with_options};

struct BuiltInRoleSpec {
    name: &'static str,
    description: &'static str,
    is_system: bool,
    permissions: &'static [&'static str],
}

const ROLE_SPECS: &[BuiltInRoleSpec] = &[
    BuiltInRoleSpec {
        name: ROLE_ADMIN,
        description: "Full administrative access to all settings, users, and media.",
        is_system: true,
        permissions: ALL_PERMISSIONS,
    },
    BuiltInRoleSpec {
        name: ROLE_MODERATOR,
        description: "Manage library, delete media, control download queue, triage requests, and view audit logs without changing system settings or users.",
        is_system: false,
        permissions: &[
            "library.view",
            "library.manage",
            "library.delete",
            "queue.view",
            "queue.manage",
            "calendar.view",
            "requests.create",
            "requests.auto_approve",
            "requests.unlimited",
            "requests.manage",
            "system.audit",
        ],
    },
    BuiltInRoleSpec {
        name: ROLE_USER,
        description: "Standard user able to browse, add, and manage library items, submit auto-approved requests, and view queue and calendar.",
        is_system: false,
        permissions: &[
            "library.view",
            "library.manage",
            "queue.view",
            "calendar.view",
            "requests.create",
            "requests.auto_approve",
        ],
    },
    BuiltInRoleSpec {
        name: ROLE_REQUESTER,
        description: "Browse libraries and Hero media pages, manage a personal watchlist, and submit quality-profile-gated media requests.",
        is_system: false,
        permissions: &["library.view", "calendar.view", "requests.create"],
    },
    BuiltInRoleSpec {
        name: ROLE_VIEWER,
        description: "Read-only access to browse the library and calendar.",
        is_system: false,
        permissions: &["library.view", "calendar.view"],
    },
];

const DEFAULT_SCHEDULES: &[(&str, i32)] = &[
    ("session_cleanup", 3600),
    ("audit_log_pruning", 86_400),
    ("housekeeping_pruning", 86_400),
    ("config_backup", 86_400),
    ("recycle_bin_cleanup", 86_400),
    ("completed_download_handling", 60),
    ("process_delayed_grabs", 60),
    ("rss_sync", 900),
    ("missing_upgrade_sweep", 3600),
    ("profile_sync", 86_400),
    ("prowlarr_sync", 86_400),
    ("anime_mapping_sync", 86_400),
    ("imdb_ratings_sync", 604_800),
    ("metadata_refresh", 43_200),
    ("library_rescan", 86_400),
    ("collection_sync", 86_400),
    ("plex_watchlist_sync", 1800),
    ("import_list_sync_all", 3600),
    ("mdblist_ratings_sync", 86_400),
    ("mdblist_watchlist_sync", 1800),
];

/// Fixed 64-bit PostgreSQL transaction-scoped advisory lock key for seeding (`"MRQSEED1"`).
const PG_SEED_ADVISORY_LOCK_KEY: i64 = 5_571_546_050_697_250_865;

async fn acquire_postgres_seed_lock(tx: &DatabaseTransaction) -> Result<()> {
    if tx.get_database_backend() == DatabaseBackend::Postgres {
        tx.execute_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            format!("SELECT pg_advisory_xact_lock({PG_SEED_ADVISORY_LOCK_KEY})"),
        ))
        .await?;
    }
    Ok(())
}

pub async fn seed_defaults(pools: &DbPools) -> Result<()> {
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                acquire_postgres_seed_lock(tx).await?;
                seed_roles_tx(tx).await?;
                seed_delay_profile_tx(tx).await?;
                seed_quality_definitions_tx(tx).await?;
                seed_builtin_quality_tx(tx).await?;
                backfill_simple_profile_groups_tx(tx).await?;
                repair_simple_profile_stage_groups_tx(tx).await?;
                seed_job_schedules_tx(tx).await?;
                Ok::<(), anyhow::Error>(())
            })
        })
        .await
}

const KEY_BUILTIN_QUALITY_SEEDED: &str = "quality.builtin_defaults_seeded";
const KEY_ANIME_QUALITY_SEEDED: &str = "quality.anime_defaults_seeded";
const KEY_SIMPLE_STAGE_GROUPS_BACKFILLED: &str = "quality.simple_stage_groups_v2_backfilled";

async fn seed_builtin_quality_tx(tx: &DatabaseTransaction) -> Result<()> {
    if settings::Entity::find_by_id(KEY_BUILTIN_QUALITY_SEEDED)
        .one(tx)
        .await?
        .is_some()
    {
        return Ok(());
    }

    let now = Utc::now().fixed_offset();

    // 1. Seed 5 built-in Custom Formats (idempotent by name)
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

    let mut scores_1080: Vec<(i64, i32)> = Vec::new();
    if let Some(&id) = cf_ids.get("TrueHD Atmos") {
        scores_1080.push((id, 500));
    }
    if let Some(&id) = cf_ids.get("LQ / Cam / Telesync") {
        scores_1080.push((id, -10_000));
    }
    if let Some(&id) = cf_ids.get("3D") {
        scores_1080.push((id, -10_000));
    }

    let mut scores_4k = scores_1080.clone();
    if let Some(&id) = cf_ids.get("Dolby Vision + HDR10") {
        scores_4k.push((id, 1500));
    }
    if let Some(&id) = cf_ids.get("HDR10+") {
        scores_4k.push((id, 600));
    }

    // 2. Seed 4 Classic (Advanced) Quality Profiles with achievable format-score cutoffs.
    type AdvancedProfileSpec<'a> = (
        &'a str,
        &'a str,
        &'a str,
        i32,
        &'a [&'a str],
        &'a [(i64, i32)],
    );
    let advanced_specs: &[AdvancedProfileSpec<'_>] = &[
        (
            "HD-1080p",
            "any",
            "Bluray-1080p",
            500,
            &["Bluray-1080p", "WEBDL-1080p", "WEBRip-1080p", "HDTV-1080p"],
            &scores_1080,
        ),
        (
            "Ultra-HD (4K HDR)",
            "any",
            "Bluray-2160p",
            2000,
            &["Bluray-2160p", "WEBDL-2160p", "WEBRip-2160p"],
            &scores_4k,
        ),
        (
            "Remux 2160p",
            "movie",
            "Remux-2160p",
            2000,
            &["Remux-2160p", "Bluray-2160p", "WEBDL-2160p"],
            &scores_4k,
        ),
        (
            "Any (720p/1080p)",
            "any",
            "Bluray-1080p",
            500,
            &[
                "Bluray-1080p",
                "WEBDL-1080p",
                "WEBRip-1080p",
                "Bluray-720p",
                "WEBDL-720p",
                "WEBRip-720p",
                "HDTV-1080p",
                "HDTV-720p",
            ],
            &scores_1080,
        ),
    ];

    for &(name, media_type, cutoff, cutoff_format_score, allowed, scores) in advanced_specs {
        insert_seeded_profile_tx(
            tx,
            name,
            media_type,
            "advanced",
            cutoff,
            cutoff_format_score,
            allowed,
            scores,
            None,
            "builtin",
            &format!("builtin:{}", name.to_ascii_lowercase().replace(' ', "-")),
            now,
        )
        .await?;
    }

    // 3. Seed 4 Simple Lifecycle Starter Profiles
    let simple_cfg_json = serde_json::to_string(&SimpleProfileConfig::default())?;
    let simple_specs: &[(&str, &str, &str, &[&str])] = &[
        (
            "1080p Movies",
            "movie",
            "Bluray-1080p",
            &["Remux-1080p", "Bluray-1080p", "WEBDL-1080p", "WEBRip-1080p"],
        ),
        (
            "4K Movies",
            "movie",
            "Bluray-2160p",
            &["Bluray-2160p", "WEBDL-2160p", "WEBRip-2160p"],
        ),
        (
            "Watch ASAP (Movies)",
            "movie",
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
            "TV Air-Night (1080p)",
            "series",
            "WEBDL-1080p",
            &[
                "WEBDL-1080p",
                "WEBRip-1080p",
                "HDTV-1080p",
                "Bluray-720p",
                "WEBDL-720p",
                "WEBRip-720p",
            ],
        ),
    ];

    for &(name, media_type, cutoff, allowed) in simple_specs {
        let slug = name.to_ascii_lowercase().replace([' ', '(', ')'], "-");
        insert_seeded_profile_tx(
            tx,
            name,
            media_type,
            "simple",
            cutoff,
            0,
            allowed,
            &[],
            Some(simple_cfg_json.clone()),
            "simple",
            &format!("simple:{slug}"),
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
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                acquire_postgres_seed_lock(tx).await?;
                if settings::Entity::find_by_id(KEY_ANIME_QUALITY_SEEDED)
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
                        "dual_audio" => &["Bluray-1080p", "WEBDL-1080p", "WEBRip-1080p"],
                        _ => &["Remux-1080p", "Bluray-1080p", "WEBDL-1080p"],
                    };
                    let cfg_json = serde_json::to_string(&preset.config)?;
                    insert_seeded_profile_tx(
                        tx,
                        preset.name,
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
    let inserted = quality_profiles::Entity::insert(quality_profiles::ActiveModel {
        name: Set(name.to_string()),
        media_type: Set(media_type.to_string()),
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

    let is_simple = mode.eq_ignore_ascii_case("simple");
    let allowed_simple_groups: HashSet<String> = if is_simple {
        allowed_tiers
            .iter()
            .filter_map(|&qname| simple_stage_group_for_tier(media_type, qname))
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
                simple_stage_group_for_tier(media_type, qname).map(str::to_string)
            } else {
                None
            };
            let allowed = allowed_tiers.contains(&qname)
                || group_name
                    .as_deref()
                    .is_some_and(|g| allowed_simple_groups.contains(&g.to_ascii_lowercase()));
            quality_profile_items::ActiveModel {
                quality_profile_id: Set(profile_id),
                position: Set(pos as i32),
                quality_name: Set(qname.to_string()),
                group_name: Set(group_name),
                allowed: Set(allowed),
                min_mb_per_min: Set(None),
                max_mb_per_min: Set(None),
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

/// One-time idempotent backfill that assigns canonical Simple stage groups (e.g., `"WEB 1080p"`,
/// `"WEB 2160p"`, `"720p HD"` / `"WEB 720p"`, `"SD / HDTV"`, `"Bluray 1080p"`, `"Bluray 2160p"`),
/// propagates `allowed = true` across sibling tiers within each enabled Simple stage, and
/// rescores + recomputes rollups for targets attached to any `mode = 'simple'` quality profile.
async fn backfill_simple_profile_groups_tx(tx: &DatabaseTransaction) -> Result<()> {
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
        let items = quality_profile_items::Entity::find()
            .filter(quality_profile_items::Column::QualityProfileId.eq(prof.id))
            .all(tx)
            .await?;

        let allowed_groups: Vec<String> = items
            .iter()
            .filter(|item| item.allowed)
            .filter_map(|item| simple_stage_group_for_tier(&prof.media_type, &item.quality_name))
            .map(str::to_ascii_lowercase)
            .collect();

        for item in items {
            let expected_group =
                simple_stage_group_for_tier(&prof.media_type, &item.quality_name).map(str::to_string);
            let expected_allowed = item.allowed
                || expected_group
                    .as_deref()
                    .is_some_and(|g| allowed_groups.iter().any(|ag| ag == &g.to_ascii_lowercase()));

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

/// Idempotent startup repair that keeps `group_name` on `mode = 'simple'` quality profiles
/// aligned with `simple_stage_group_for_tier` (for example clearing stale `"720p HD"` from
/// `HDTV-720p` on Movie profiles created before Wave 3) without ever modifying user-chosen
/// per-tier `allowed` flags.
async fn repair_simple_profile_stage_groups_tx(tx: &DatabaseTransaction) -> Result<()> {
    let simple_profiles = quality_profiles::Entity::find()
        .filter(quality_profiles::Column::Mode.eq("simple"))
        .all(tx)
        .await?;

    let empty_ruleset = CompiledRuleset::default();
    for prof in simple_profiles {
        let items = quality_profile_items::Entity::find()
            .filter(quality_profile_items::Column::QualityProfileId.eq(prof.id))
            .all(tx)
            .await?;

        let mut changed = false;
        for item in items {
            let expected_group =
                simple_stage_group_for_tier(&prof.media_type, &item.quality_name)
                    .map(str::to_string);
            if item.group_name != expected_group {
                let mut active: quality_profile_items::ActiveModel = item.into();
                active.group_name = Set(expected_group);
                active.update(tx).await?;
                changed = true;
            }
        }

        if changed
            && let Some(domain_prof) =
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

    Ok(())
}

async fn seed_roles_tx(tx: &DatabaseTransaction) -> Result<()> {
    let now = Utc::now().fixed_offset();
    let existing_roles: HashMap<String, i64> = roles::Entity::find()
        .all(tx)
        .await?
        .into_iter()
        .map(|r| (r.name, r.id))
        .collect();

    for spec in ROLE_SPECS {
        let (role_id, newly_created) = if let Some(&id) = existing_roles.get(spec.name) {
            (id, false)
        } else {
            let inserted = roles::Entity::insert(roles::ActiveModel {
                name: Set(spec.name.to_string()),
                description: Set(spec.description.to_string()),
                is_system: Set(spec.is_system),
                created_at: Set(now),
                updated_at: Set(now),
                ..Default::default()
            })
            .on_conflict(
                OnConflict::column(roles::Column::Name)
                    .do_nothing()
                    .to_owned(),
            )
            .exec_with_returning_keys(tx)
            .await?;

            if let Some(id) = inserted.into_iter().next() {
                (id, true)
            } else if let Some(existing) = roles::Entity::find()
                .filter(roles::Column::Name.eq(spec.name))
                .one(tx)
                .await?
            {
                (existing.id, false)
            } else {
                continue;
            }
        };

        // Only seed permissions for newly created roles OR the immutable `is_system` role (`Admin`),
        // so admin permission revocations on non-system roles persist across restarts.
        if !newly_created && !spec.is_system {
            continue;
        }

        let existing_perms: HashSet<String> = if newly_created {
            HashSet::new()
        } else {
            role_permissions::Entity::find()
                .filter(role_permissions::Column::RoleId.eq(role_id))
                .all(tx)
                .await?
                .into_iter()
                .map(|p| p.permission)
                .collect()
        };

        for perm in spec.permissions {
            if existing_perms.contains(*perm) {
                continue;
            }
            let model = role_permissions::ActiveModel {
                role_id: Set(role_id),
                permission: Set((*perm).to_string()),
            };
            role_permissions::Entity::insert(model)
                .on_conflict_do_nothing()
                .exec(tx)
                .await?;
        }
    }
    Ok(())
}

async fn seed_delay_profile_tx(tx: &DatabaseTransaction) -> Result<()> {
    if delay_profiles::Entity::find().count(tx).await? > 0 {
        return Ok(());
    }
    let now = Utc::now().fixed_offset();
    let model = delay_profiles::ActiveModel {
        name: Set("Default".to_string()),
        priority: Set(100),
        enabled: Set(true),
        is_default: Set(true),
        preferred_protocol: Set("usenet".to_string()),
        usenet_delay_mins: Set(0),
        torrent_delay_mins: Set(0),
        fallback_protocol_delay_mins: Set(60),
        min_usenet_age_mins: Set(15),
        bypass_if_highest_quality: Set(true),
        bypass_if_above_cf_score: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    };
    // Bare `ON CONFLICT DO NOTHING` (no target column) also catches conflicts on the
    // partial unique index `uq_delay_profiles_single_default`.
    delay_profiles::Entity::insert(model)
        .on_conflict(OnConflict::new().do_nothing().to_owned())
        .exec_without_returning(tx)
        .await?;
    Ok(())
}

async fn seed_quality_definitions_tx(tx: &DatabaseTransaction) -> Result<()> {
    let existing: HashSet<String> = quality_definitions::Entity::find()
        .all(tx)
        .await?
        .into_iter()
        .map(|d| d.quality_name)
        .collect();

    let default_defs = marquee_domain::quality::preset_size_limits("trash");
    for tier in default_defs.tiers {
        if existing.contains(&tier.name) {
            continue;
        }
        let model = quality_definitions::ActiveModel {
            quality_name: Set(tier.name.clone()),
            title: Set(tier.name),
            min_mb_per_min: Set(tier.min_mb_per_min),
            max_mb_per_min: Set(tier.max_mb_per_min),
            preferred_mb_per_min: Set(None),
            ..Default::default()
        };
        quality_definitions::Entity::insert(model)
            .on_conflict(
                OnConflict::column(quality_definitions::Column::QualityName)
                    .do_nothing()
                    .to_owned(),
            )
            .exec_without_returning(tx)
            .await?;
    }
    Ok(())
}

async fn seed_job_schedules_tx(tx: &DatabaseTransaction) -> Result<()> {
    let existing: HashSet<String> = job_schedules::Entity::find()
        .all(tx)
        .await?
        .into_iter()
        .map(|s| s.task_key)
        .collect();

    let now = Utc::now();
    let mut daily_slot: i64 = 0;
    for &(task_key, interval_secs) in DEFAULT_SCHEDULES {
        let stagger_secs = if interval_secs == 86_400 {
            daily_slot += 1;
            daily_slot * 1800
        } else {
            0
        };
        if existing.contains(task_key) {
            continue;
        }
        let next_run_at =
            (now + Duration::seconds(i64::from(interval_secs) + stagger_secs)).fixed_offset();
        let model = job_schedules::ActiveModel {
            task_key: Set(task_key.to_string()),
            enabled: Set(true),
            interval_secs: Set(interval_secs),
            last_run_at: Set(None),
            next_run_at: Set(next_run_at),
            last_status: Set(None),
            last_message: Set(None),
            last_duration_ms: Set(None),
        };
        job_schedules::Entity::insert(model)
            .on_conflict_do_nothing()
            .exec(tx)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn seed_sets_achievable_advanced_cutoffs_housekeeping_and_staggered_daily_schedules() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("seed_test.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = DbPools::connect_and_migrate(&url).await.unwrap();

        let profiles = quality_profiles::Entity::find()
            .all(pools.read().conn())
            .await
            .unwrap();
        let cutoff_of = |name: &str| {
            profiles
                .iter()
                .find(|p| p.name == name)
                .map(|p| p.cutoff_format_score)
        };
        assert_eq!(cutoff_of("HD-1080p"), Some(500));
        assert_eq!(cutoff_of("Any (720p/1080p)"), Some(500));
        assert_eq!(cutoff_of("Ultra-HD (4K HDR)"), Some(2000));
        assert_eq!(cutoff_of("Remux 2160p"), Some(2000));

        let schedules = job_schedules::Entity::find()
            .all(pools.read().conn())
            .await
            .unwrap();
        assert!(
            schedules
                .iter()
                .any(|s| s.task_key == "housekeeping_pruning" && s.interval_secs == 86_400),
            "expected daily housekeeping_pruning schedule"
        );

        assert!(
            schedules
                .iter()
                .any(|s| s.task_key == "imdb_ratings_sync" && s.interval_secs == 604_800),
            "expected weekly imdb_ratings_sync schedule"
        );

        let mut daily_next_runs: Vec<i64> = schedules
            .iter()
            .filter(|s| s.interval_secs == 86_400)
            .map(|s| s.next_run_at.timestamp())
            .collect();
        daily_next_runs.sort_unstable();
        assert!(daily_next_runs.len() >= 8);
        for pair in daily_next_runs.windows(2) {
            assert_eq!(
                pair[1] - pair[0],
                1800,
                "daily schedules must be staggered by 30 minutes"
            );
        }
    }
}
