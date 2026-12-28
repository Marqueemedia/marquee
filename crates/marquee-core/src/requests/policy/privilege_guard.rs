//! Sidecar `UserPrivilegeGuard` enforcing non-RBAC request-policy anti-escalation on Core IAM.
//!
//! Owns [`RequestUserPrivilegeGuard`], validating that non-Admin actors cannot assign roles,
//! manage target users, or mutate/delete roles holding quality profiles, `auto_approve`, or
//! rolling-window quotas exceeding their own effective privileges.
//! Does *not* own request policy CRUD (`role_policies`, `user_policies`) or policy resolution
//! math (`evaluation`).
//! Invariants: executes inside the caller's existing `DatabaseTransaction` with zero external I/O.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::str::FromStr;

use marquee_db::entities::{role_request_profile_grants, role_request_quotas};
use marquee_domain::{
    MediaType, QualityProfileId, QuotaOverrideSpec, RoleProfileGrantSpec, resolve_effective_quotas,
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

use super::super::types::RequestSettings;
use super::CONFIG_KEY_REQUESTS_SETTINGS;
use super::evaluation::{
    compute_effective_quota_limits_conn, ensure_actor_can_grant_request_policy_conn,
    ensure_quota_limits_within_actor, is_unlimited_quota, is_unrestricted_manager,
    resolve_principal_profile_grants_conn,
};
use super::role_quota_to_spec;
use crate::auth::{AuthMethod, AuthPrincipal};
use crate::config_store::ConfigStore;
use crate::error::CoreError;
use crate::hooks::UserPrivilegeGuard;
use crate::iam::load_roles_effective_permissions_conn;

/// Sidecar [`UserPrivilegeGuard`] enforcing non-RBAC request-policy anti-escalation
/// (`role_request_*`, `user_request_*`, `auto_approve`, and quotas) on Core IAM mutations
/// and automated-action delegation without Core `iam/` importing request tables.
pub struct RequestUserPrivilegeGuard {
    config_store: ConfigStore,
}

impl RequestUserPrivilegeGuard {
    pub fn new(config_store: ConfigStore) -> Self {
        Self { config_store }
    }
}

#[async_trait::async_trait]
impl UserPrivilegeGuard for RequestUserPrivilegeGuard {
    async fn ensure_actor_can_assign_roles_tx(
        &self,
        tx: &sea_orm::DatabaseTransaction,
        live_actor: &AuthPrincipal,
        role_ids: &[i64],
    ) -> Result<(), CoreError> {
        if live_actor.is_effective_admin() {
            return Ok(());
        }
        let (grant_rows, quota_rows) = if role_ids.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            let grants = role_request_profile_grants::Entity::find()
                .filter(role_request_profile_grants::Column::RoleId.is_in(role_ids.to_vec()))
                .all(tx)
                .await?;
            let quotas = role_request_quotas::Entity::find()
                .filter(role_request_quotas::Column::RoleId.is_in(role_ids.to_vec()))
                .all(tx)
                .await?;
            (grants, quotas)
        };

        let actor_unlimited = is_unlimited_quota(live_actor);
        if grant_rows.is_empty() && actor_unlimited {
            return Ok(());
        }

        let req_settings: RequestSettings = self
            .config_store
            .get_json_tx(tx, CONFIG_KEY_REQUESTS_SETTINGS)
            .await?
            .unwrap_or_default();

        if !grant_rows.is_empty() {
            let assigned_perms = load_roles_effective_permissions_conn(tx, role_ids).await?;
            let target_has_global_auto = assigned_perms.contains("requests.auto_approve");
            let combined_grants: Vec<RoleProfileGrantSpec> = grant_rows
                .into_iter()
                .filter_map(|g| {
                    Some(RoleProfileGrantSpec {
                        media_type: MediaType::from_str(&g.media_type).ok()?,
                        quality_profile_id: QualityProfileId::new(g.quality_profile_id),
                        auto_approve: g.auto_approve,
                    })
                })
                .collect();
            ensure_actor_can_grant_request_policy_conn(
                tx,
                live_actor,
                &req_settings,
                None,
                target_has_global_auto,
                &combined_grants,
                &[],
                QuotaOverrideSpec::default(),
            )
            .await?;
        }

        if !actor_unlimited {
            // Resolve post-assignment effective quota INCLUDING global-default fallback for
            // empty `role_ids` or `None` role-quota fields so removing/omitting a role cannot
            // silently escalate a user to higher/unlimited global defaults.
            let role_quota_specs: Vec<QuotaOverrideSpec> =
                quota_rows.iter().map(role_quota_to_spec).collect();
            let assigned_limits = resolve_effective_quotas(
                false,
                req_settings.quota_defaults(),
                &role_quota_specs,
                None,
            );
            let actor_limits =
                compute_effective_quota_limits_conn(tx, live_actor, &req_settings).await?;
            ensure_quota_limits_within_actor(assigned_limits, actor_limits, "assign")?;
        }

        Ok(())
    }

    async fn ensure_actor_can_manage_target_user_tx(
        &self,
        tx: &sea_orm::DatabaseTransaction,
        live_actor: &AuthPrincipal,
        target_principal: &AuthPrincipal,
    ) -> Result<(), CoreError> {
        if live_actor.is_effective_admin() {
            return Ok(());
        }
        // Unrestricted interactive sessions already hold all of their own privileges;
        // scoped API keys targeting self are NOT exempted.
        if live_actor.user_id == target_principal.user_id
            && matches!(live_actor.auth_method, AuthMethod::Session)
        {
            return Ok(());
        }

        for mt in [MediaType::Movie, MediaType::Series, MediaType::Anime] {
            let (target_grants, _) =
                resolve_principal_profile_grants_conn(tx, target_principal, mt).await?;
            if target_grants.is_empty() {
                continue;
            }
            let (actor_grants, _) =
                resolve_principal_profile_grants_conn(tx, live_actor, mt).await?;
            let actor_map: HashMap<QualityProfileId, bool> = actor_grants
                .into_iter()
                .map(|g| (g.quality_profile_id, g.auto_approve))
                .collect();
            for tg in target_grants {
                let Some(&actor_auto) = actor_map.get(&tg.quality_profile_id) else {
                    return Err(CoreError::Forbidden(
                        "Cannot manage a user who holds request quality profile access you do not hold"
                            .to_string(),
                    ));
                };
                if tg.auto_approve && !actor_auto {
                    return Err(CoreError::Forbidden(
                        "Cannot manage a user who holds auto-approve request privileges you do not hold"
                            .to_string(),
                    ));
                }
            }
        }

        if !is_unlimited_quota(live_actor) {
            let req_settings: RequestSettings = self
                .config_store
                .get_json_tx(tx, CONFIG_KEY_REQUESTS_SETTINGS)
                .await?
                .unwrap_or_default();
            let target_limits =
                compute_effective_quota_limits_conn(tx, target_principal, &req_settings).await?;
            let actor_limits =
                compute_effective_quota_limits_conn(tx, live_actor, &req_settings).await?;
            ensure_quota_limits_within_actor(
                target_limits,
                actor_limits,
                "manage a user who holds",
            )?;
        }

        Ok(())
    }

    async fn ensure_actor_can_manage_role_policy_tx(
        &self,
        tx: &sea_orm::DatabaseTransaction,
        live_actor: &AuthPrincipal,
        role_id: i64,
        effective_role_permissions: &BTreeSet<String>,
    ) -> Result<(), CoreError> {
        if live_actor.is_effective_admin() {
            return Ok(());
        }

        let grant_rows = role_request_profile_grants::Entity::find()
            .filter(role_request_profile_grants::Column::RoleId.eq(role_id))
            .all(tx)
            .await?;
        let role_quota = role_request_quotas::Entity::find_by_id(role_id)
            .one(tx)
            .await?
            .map(|q| role_quota_to_spec(&q))
            .unwrap_or_default();

        let role_has_global_auto = effective_role_permissions.contains("requests.auto_approve");
        let role_is_unlimited = effective_role_permissions.contains("requests.unlimited");

        if !grant_rows.is_empty() && !is_unrestricted_manager(live_actor) {
            let mut needed_by_mt: BTreeMap<MediaType, Vec<(QualityProfileId, bool)>> =
                BTreeMap::new();
            for g in &grant_rows {
                if let Ok(mt) = MediaType::from_str(&g.media_type) {
                    let eff_auto = g.auto_approve.unwrap_or(role_has_global_auto);
                    needed_by_mt
                        .entry(mt)
                        .or_default()
                        .push((QualityProfileId::new(g.quality_profile_id), eff_auto));
                }
            }
            for (mt, entries) in needed_by_mt {
                let (actor_grants, _) =
                    resolve_principal_profile_grants_conn(tx, live_actor, mt).await?;
                let actor_map: HashMap<QualityProfileId, bool> = actor_grants
                    .into_iter()
                    .map(|g| (g.quality_profile_id, g.auto_approve))
                    .collect();
                for (pid, eff_auto) in entries {
                    let Some(&actor_auto) = actor_map.get(&pid) else {
                        return Err(CoreError::Forbidden(format!(
                            "Cannot manage a role holding {} quality profile {} you do not hold",
                            mt.as_str(),
                            pid.as_i64()
                        )));
                    };
                    if eff_auto && !actor_auto {
                        return Err(CoreError::Forbidden(format!(
                            "Cannot manage a role holding auto-approve on {} quality profile {} you do not hold",
                            mt.as_str(),
                            pid.as_i64()
                        )));
                    }
                }
            }
        }

        if !is_unlimited_quota(live_actor) {
            if role_is_unlimited {
                return Err(CoreError::Forbidden(
                    "Cannot manage a role granting unlimited request quota without 'requests.unlimited' permission"
                        .to_string(),
                ));
            }
            let req_settings: RequestSettings = self
                .config_store
                .get_json_tx(tx, CONFIG_KEY_REQUESTS_SETTINGS)
                .await?
                .unwrap_or_default();
            let role_limits = resolve_effective_quotas(
                false,
                req_settings.quota_defaults(),
                &[role_quota],
                None,
            );
            let actor_limits =
                compute_effective_quota_limits_conn(tx, live_actor, &req_settings).await?;
            ensure_quota_limits_within_actor(role_limits, actor_limits, "manage a role holding")?;
        }

        Ok(())
    }
}
