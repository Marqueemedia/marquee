//! Application-level runtime bootstrap & idempotent default seeding.
//!
//! Owns built-in RBAC role specs (`ROLE_SPECS`), default delay profile, `instance_client_id`
//! seeding, and scheduled job seeding derived directly from [`crate::jobs::ALL_JOB_SPECS`].
//! Delegates quality seeding/repair to `bootstrap::quality` and one-time data backfills to
//! `bootstrap::backfills`. Does *not* own database connection pools or schema migrations.
//! Invariants: idempotent across restarts, preserves admin-revoked non-system role permissions,
//! and acquires a transaction-scoped PostgreSQL advisory lock to serialize concurrent boots.

mod backfills;
mod quality;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use chrono::{Duration, Utc};
use marquee_domain::permissions::{
    ALL_PERMISSIONS, ROLE_ADMIN, ROLE_MODERATOR, ROLE_REQUESTER, ROLE_USER, ROLE_VIEWER,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, PaginatorTrait, QueryFilter,
    Set, sea_query::OnConflict,
};

use marquee_db::entities::{
    delay_profiles, job_schedules, role_permissions, roles, settings,
};
use marquee_db::pools::DbPools;

use self::backfills::{
    backfill_personal_lists_permission_tx, backfill_series_target_rollups_tx,
    backfill_simple_profile_default_labels_tx, backfill_simple_profile_groups_tx,
};
use self::quality::{
    repair_simple_profile_stage_groups_tx, seed_builtin_quality_tx, seed_quality_definitions_tx,
};

pub use self::backfills::KEY_PERSONAL_LISTS_PERM_BACKFILLED;
pub use self::quality::{seed_anime_profiles_if_needed, seed_recommended_anime_profiles};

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
            "lists.personal",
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
            "lists.personal",
        ],
    },
    BuiltInRoleSpec {
        name: ROLE_REQUESTER,
        description: "Browse libraries and Hero media pages, manage a personal watchlist, and submit quality-profile-gated media requests.",
        is_system: false,
        permissions: &[
            "library.view",
            "calendar.view",
            "requests.create",
            "lists.personal",
        ],
    },
    BuiltInRoleSpec {
        name: ROLE_VIEWER,
        description: "Read-only access to browse the library and calendar.",
        is_system: false,
        permissions: &["library.view", "calendar.view"],
    },
];

/// Fixed 64-bit PostgreSQL transaction-scoped advisory lock key for seeding (`"MRQSEED1"`).
const PG_SEED_ADVISORY_LOCK_KEY: i64 = 5_571_546_050_697_250_865;

pub(super) async fn acquire_postgres_seed_lock(tx: &DatabaseTransaction) -> Result<()> {
    marquee_db::acquire_tx_advisory_lock_key(tx, PG_SEED_ADVISORY_LOCK_KEY).await?;
    Ok(())
}

/// Connects to the database, runs SeaORM migrations, and seeds idempotent application defaults.
pub async fn connect_migrate_and_bootstrap(database_url: &str) -> Result<DbPools> {
    let pools = DbPools::connect_and_migrate(database_url).await?;
    bootstrap_defaults(&pools)
        .await
        .context("Failed to bootstrap default v2 records")?;
    Ok(pools)
}

/// Seeds idempotent runtime defaults (RBAC roles, quality definitions/profiles, delay profile,
/// and `JobSpec`-derived schedules) inside a single transaction guarded by a PostgreSQL advisory lock.
pub async fn bootstrap_defaults(pools: &DbPools) -> Result<()> {
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                acquire_postgres_seed_lock(tx).await?;
                seed_roles_tx(tx).await?;
                backfill_personal_lists_permission_tx(tx).await?;
                seed_instance_client_id_tx(tx).await?;
                seed_system_instance_id_tx(tx).await?;
                seed_delay_profile_tx(tx).await?;
                seed_quality_definitions_tx(tx).await?;
                Box::pin(seed_builtin_quality_tx(tx)).await?;
                Box::pin(backfill_simple_profile_default_labels_tx(tx)).await?;
                Box::pin(backfill_simple_profile_groups_tx(tx)).await?;
                Box::pin(repair_simple_profile_stage_groups_tx(tx)).await?;
                Box::pin(backfill_series_target_rollups_tx(tx)).await?;
                seed_job_schedules_tx(tx).await?;
                Ok::<(), anyhow::Error>(())
            })
        })
        .await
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

async fn seed_instance_client_id_tx(tx: &DatabaseTransaction) -> Result<()> {
    let key = crate::config_store::INSTANCE_CLIENT_ID_SETTING_KEY;
    let now = Utc::now().fixed_offset();
    if let Some(existing) = settings::Entity::find_by_id(key).one(tx).await? {
        if !existing.value_text.trim().is_empty() {
            return Ok(());
        }
        // Repair an existing blank/whitespace row instead of leaving instance_client_id empty.
        let mut am: settings::ActiveModel = existing.into();
        am.value_text = Set(format!("marquee-auth-{}", uuid::Uuid::new_v4()));
        am.encrypted = Set(false);
        am.updated_at = Set(now);
        am.update(tx).await?;
        return Ok(());
    }
    let generated = format!("marquee-auth-{}", uuid::Uuid::new_v4());
    match settings::Entity::insert(settings::ActiveModel {
        key: Set(key.to_string()),
        schema_version: Set(1),
        value_text: Set(generated),
        encrypted: Set(false),
        updated_at: Set(now),
    })
    .on_conflict(
        OnConflict::column(settings::Column::Key)
            .do_nothing()
            .to_owned(),
    )
    .exec(tx)
    .await
    {
        Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => Ok(()),
        Err(err) => Err(err.into()),
    }
}

async fn seed_system_instance_id_tx(tx: &DatabaseTransaction) -> Result<()> {
    let key = crate::config_store::SYSTEM_INSTANCE_ID_SETTING_KEY;
    let now = Utc::now().fixed_offset();
    if let Some(existing) = settings::Entity::find_by_id(key).one(tx).await? {
        if !existing.encrypted
            && existing.value_text == existing.value_text.trim()
            && uuid::Uuid::parse_str(&existing.value_text).is_ok_and(|u| !u.is_nil())
        {
            return Ok(());
        }
        let mut am: settings::ActiveModel = existing.into();
        am.value_text = Set(uuid::Uuid::new_v4().to_string());
        am.encrypted = Set(false);
        am.updated_at = Set(now);
        am.update(tx).await?;
        return Ok(());
    }
    let generated = uuid::Uuid::new_v4().to_string();
    match settings::Entity::insert(settings::ActiveModel {
        key: Set(key.to_string()),
        schema_version: Set(1),
        value_text: Set(generated),
        encrypted: Set(false),
        updated_at: Set(now),
    })
    .on_conflict(
        OnConflict::column(settings::Column::Key)
            .do_nothing()
            .to_owned(),
    )
    .exec(tx)
    .await
    {
        Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => Ok(()),
        Err(err) => Err(err.into()),
    }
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
        media_type: Set("any".to_string()),
        enable_usenet: Set(true),
        enable_torrent: Set(true),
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
    // Bare `ON CONFLICT DO NOTHING` also catches conflicts on `uq_delay_profiles_single_default`.
    delay_profiles::Entity::insert(model)
        .on_conflict(OnConflict::new().do_nothing().to_owned())
        .exec_without_returning(tx)
        .await?;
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
    for spec in crate::jobs::ALL_JOB_SPECS {
        let Some(interval_secs) = spec.default_interval_secs else {
            continue;
        };
        let task_key = spec.kind;
        let is_fast_initial_anime_sync = task_key == "anime_mapping_sync";
        let stagger_secs = if interval_secs == 86_400 && !is_fast_initial_anime_sync {
            daily_slot += 1;
            daily_slot * 1800
        } else {
            0
        };
        if existing.contains(task_key) {
            continue;
        }
        let next_run_at = if is_fast_initial_anime_sync {
            (now + Duration::seconds(30)).fixed_offset()
        } else {
            (now + Duration::seconds(i64::from(interval_secs) + stagger_secs)).fixed_offset()
        };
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
