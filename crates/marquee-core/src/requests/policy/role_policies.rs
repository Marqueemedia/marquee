//! Role-level request profile grants and default quota CRUD.
//!
//! Owns `list_role_policies`, `get_role_policy`, and `put_role_policy_for_actor`. Does *not* own
//! per-user overrides (`user_policies`) or policy resolution/anti-escalation math (`evaluation`).
//! Invariants: requires an interactive session, serializes writes under PG advisory lock
//! `marquee:req:policy:role:{role_id}`, enforces live-DB RBAC + profile/quota anti-escalation,
//! and writes `audit_logs` transactionally.

use std::collections::HashMap;
use std::str::FromStr;

use chrono::Utc;
use marquee_db::acquire_tx_advisory_locks;
use marquee_db::entities::{role_request_profile_grants, role_request_quotas};
use marquee_domain::{MediaType, QualityProfileId, QuotaOverrideSpec, RoleId, RoleProfileGrantSpec};
use sea_orm::sea_query::OnConflict;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use serde_json::json;

use super::super::RequestService;
use super::super::types::{RoleRequestPolicyView, UpdateRoleRequestPolicyInput};
use super::CONFIG_KEY_REQUESTS_SETTINGS;
use super::evaluation::{
    ensure_actor_can_grant_policy_privileges, ensure_actor_can_grant_request_policy_conn,
    validate_and_dedup_role_grants, validate_quota_override,
};
use super::privilege_guard::RequestUserPrivilegeGuard;
use crate::auth::{AuditContext, AuthMethod, AuthPrincipal, record_audit_tx};
use crate::error::CoreError;
use crate::hooks::UserPrivilegeGuard;
use crate::iam::{IamService, ManageRoleOptions};

pub(crate) fn role_quota_to_spec(q: &role_request_quotas::Model) -> QuotaOverrideSpec {
    QuotaOverrideSpec {
        movie_limit: q.movie_limit,
        movie_window_days: q.movie_window_days,
        tv_limit: q.tv_limit,
        tv_window_days: q.tv_window_days,
    }
}

impl RequestService {
    /// Lists all roles together with their request profile grants and quota defaults (`ReadDb`).
    pub async fn list_role_policies(&self) -> Result<Vec<RoleRequestPolicyView>, CoreError> {
        let conn = self.db.read().conn();
        let all_roles = IamService::list_role_summaries_conn(conn).await?;
        let all_grants = role_request_profile_grants::Entity::find()
            .order_by_asc(role_request_profile_grants::Column::MediaType)
            .order_by_asc(role_request_profile_grants::Column::QualityProfileId)
            .all(conn)
            .await?;
        let all_quotas = role_request_quotas::Entity::find().all(conn).await?;

        let mut grants_by_role: HashMap<i64, Vec<RoleProfileGrantSpec>> = HashMap::new();
        for g in all_grants {
            if let Ok(mt) = MediaType::from_str(&g.media_type) {
                grants_by_role
                    .entry(g.role_id)
                    .or_default()
                    .push(RoleProfileGrantSpec {
                        media_type: mt,
                        quality_profile_id: QualityProfileId::new(g.quality_profile_id),
                        auto_approve: g.auto_approve,
                    });
            }
        }

        let quotas_by_role: HashMap<i64, QuotaOverrideSpec> = all_quotas
            .into_iter()
            .map(|q| (q.role_id, role_quota_to_spec(&q)))
            .collect();

        Ok(all_roles
            .into_iter()
            .map(|r| RoleRequestPolicyView {
                role_id: RoleId::new(r.id),
                role_name: r.name,
                is_system: r.is_system,
                permissions: r.effective_permissions.into_iter().collect(),
                profile_grants: grants_by_role.remove(&r.id).unwrap_or_default(),
                quota: quotas_by_role.get(&r.id).copied().unwrap_or_default(),
            })
            .collect())
    }

    /// Reads a single role's request profile grants and default quota (`ReadDb`).
    pub async fn get_role_policy(&self, role_id: RoleId) -> Result<RoleRequestPolicyView, CoreError> {
        let conn = self.db.read().conn();
        let Some(role) = IamService::get_role_summary_conn(conn, role_id.as_i64()).await? else {
            return Err(CoreError::NotFound(format!(
                "Role {} not found",
                role_id.as_i64()
            )));
        };

        let grants = role_request_profile_grants::Entity::find()
            .filter(role_request_profile_grants::Column::RoleId.eq(role.id))
            .order_by_asc(role_request_profile_grants::Column::MediaType)
            .order_by_asc(role_request_profile_grants::Column::QualityProfileId)
            .all(conn)
            .await?;
        let mut profile_grants = Vec::with_capacity(grants.len());
        for g in grants {
            if let Ok(mt) = MediaType::from_str(&g.media_type) {
                profile_grants.push(RoleProfileGrantSpec {
                    media_type: mt,
                    quality_profile_id: QualityProfileId::new(g.quality_profile_id),
                    auto_approve: g.auto_approve,
                });
            }
        }

        let quota = role_request_quotas::Entity::find_by_id(role.id)
            .one(conn)
            .await?
            .map(|q| role_quota_to_spec(&q))
            .unwrap_or_default();

        Ok(RoleRequestPolicyView {
            role_id: RoleId::new(role.id),
            role_name: role.name,
            is_system: role.is_system,
            permissions: role.effective_permissions.into_iter().collect(),
            profile_grants,
            quota,
        })
    }

    /// Updates a role's request policy under strict interactive-session, live-DB anti-escalation,
    /// advisory-lock serialization, and transactional audit logging.
    pub async fn put_role_policy_for_actor(
        &self,
        actor: &AuthPrincipal,
        role_id: RoleId,
        input: UpdateRoleRequestPolicyInput,
        audit: AuditContext,
    ) -> Result<RoleRequestPolicyView, CoreError> {
        actor.require_session()?;
        if !actor.has_permission("system.users") && !actor.has_permission("requests.manage") {
            return Err(CoreError::Forbidden(
                "Missing required permission 'system.users' or 'requests.manage'".to_string(),
            ));
        }
        validate_quota_override(&input.quota)?;
        ensure_actor_can_grant_policy_privileges(
            actor,
            input
                .profile_grants
                .iter()
                .any(|g| g.auto_approve == Some(true)),
            input.quota.movie_limit == Some(0) || input.quota.tv_limit == Some(0),
        )?;

        let now = Utc::now().fixed_offset();
        let actor_clone = actor.clone();
        let actor_is_scoped_key = matches!(actor.auth_method, AuthMethod::ApiKey { scoped: true });
        let config_store = self.config_store.clone();

        self.db
            .write_tx_retry(|tx| {
                let grants = input.profile_grants.clone();
                let quota = input.quota;
                let actor_clone = actor_clone.clone();
                let audit = audit.clone();
                let config_store = config_store.clone();
                Box::pin(async move {
                    let lock_key = format!("marquee:req:policy:role:{}", role_id.as_i64());
                    acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;

                    let (_live_actor_ctx, role) = IamService::ensure_actor_can_manage_role_tx(
                        tx,
                        Some(actor_clone.user_id),
                        Some(&actor_clone.permissions),
                        actor_is_scoped_key,
                        role_id.as_i64(),
                        ManageRoleOptions {
                            required_any_perms: &["system.users", "requests.manage"],
                            forbid_non_admin_system_roles: true,
                            forbid_self_held_role: true,
                            block_moderator_privileged_roles: false,
                        },
                    )
                    .await?;
                    let live_actor =
                        IamService::resolve_live_principal_tx(tx, &actor_clone).await?;

                    // Verify actor may manage the target role's existing non-RBAC request policy.
                    RequestUserPrivilegeGuard::new(config_store.clone())
                        .ensure_actor_can_manage_role_policy_tx(
                            tx,
                            &live_actor,
                            role_id.as_i64(),
                            &role.effective_permissions,
                        )
                        .await?;

                    let dedup_grants = validate_and_dedup_role_grants(tx, grants).await?;
                    let req_settings = config_store
                        .get_json_tx(tx, CONFIG_KEY_REQUESTS_SETTINGS)
                        .await?
                        .unwrap_or_default();
                    ensure_actor_can_grant_request_policy_conn(
                        tx,
                        &live_actor,
                        &req_settings,
                        None,
                        role.effective_permissions.contains("requests.auto_approve"),
                        &dedup_grants,
                        &[],
                        quota,
                    )
                    .await?;

                    // Diff-based update on `role_request_profile_grants` (preserve unchanged rows).
                    let existing_grants = role_request_profile_grants::Entity::find()
                        .filter(role_request_profile_grants::Column::RoleId.eq(role_id.as_i64()))
                        .all(tx)
                        .await?;
                    let existing_map: std::collections::BTreeMap<(String, i64), role_request_profile_grants::Model> =
                        existing_grants
                            .into_iter()
                            .map(|g| ((g.media_type.clone(), g.quality_profile_id), g))
                            .collect();
                    let desired_map: std::collections::BTreeMap<(String, i64), Option<bool>> =
                        dedup_grants
                            .iter()
                            .map(|g| {
                                (
                                    (g.media_type.as_str().to_string(), g.quality_profile_id.as_i64()),
                                    g.auto_approve,
                                )
                            })
                            .collect();
                    let removed_ids: Vec<i64> = existing_map
                        .iter()
                        .filter(|(k, _)| !desired_map.contains_key(*k))
                        .map(|(_, m)| m.id)
                        .collect();
                    if !removed_ids.is_empty() {
                        role_request_profile_grants::Entity::delete_many()
                            .filter(role_request_profile_grants::Column::Id.is_in(removed_ids))
                            .exec(tx)
                            .await?;
                    }
                    for ((mt, pid), auto_approve) in desired_map {
                        if let Some(cur) = existing_map.get(&(mt.clone(), pid)) {
                            if cur.auto_approve != auto_approve {
                                let mut am: role_request_profile_grants::ActiveModel =
                                    cur.clone().into();
                                am.auto_approve = Set(auto_approve);
                                am.updated_at = Set(now);
                                am.update(tx).await?;
                            }
                        } else {
                            role_request_profile_grants::ActiveModel {
                                role_id: Set(role_id.as_i64()),
                                media_type: Set(mt),
                                quality_profile_id: Set(pid),
                                auto_approve: Set(auto_approve),
                                created_at: Set(now),
                                updated_at: Set(now),
                                ..Default::default()
                            }
                            .insert(tx)
                            .await?;
                        }
                    }

                    if quota == QuotaOverrideSpec::default() {
                        role_request_quotas::Entity::delete_by_id(role_id.as_i64())
                            .exec(tx)
                            .await?;
                    } else {
                        let model = role_request_quotas::ActiveModel {
                            role_id: Set(role_id.as_i64()),
                            movie_limit: Set(quota.movie_limit),
                            movie_window_days: Set(quota.movie_window_days),
                            tv_limit: Set(quota.tv_limit),
                            tv_window_days: Set(quota.tv_window_days),
                            updated_at: Set(now),
                        };
                        role_request_quotas::Entity::insert(model)
                            .on_conflict(
                                OnConflict::column(role_request_quotas::Column::RoleId)
                                    .update_columns([
                                        role_request_quotas::Column::MovieLimit,
                                        role_request_quotas::Column::MovieWindowDays,
                                        role_request_quotas::Column::TvLimit,
                                        role_request_quotas::Column::TvWindowDays,
                                        role_request_quotas::Column::UpdatedAt,
                                    ])
                                    .to_owned(),
                            )
                            .exec(tx)
                            .await?;
                    }

                    let actor_uid = actor_clone.user_id.to_string();
                    record_audit_tx(
                        tx,
                        Some(&actor_uid),
                        "requests.role_policy_updated",
                        Some("requests"),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "role_id": role_id.as_i64(),
                            "role_name": role.name,
                            "grants_count": dedup_grants.len(),
                            "profile_grants": dedup_grants,
                            "quota": quota,
                        })),
                    )
                    .await?;

                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        self.get_role_policy(role_id).await
    }
}
