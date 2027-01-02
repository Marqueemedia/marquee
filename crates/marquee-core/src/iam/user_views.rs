//! Read-side IAM user projections (`list_users`, `get_user`) and user UI preferences.
//!
//! Owns `build_user_view`, `list_users`, `get_user`, `get_user_preferences`, and
//! `update_user_preferences`.
//! Does *not* own user creation/mutation (`iam::users`) or permission overrides
//! (`iam::user_overrides`).
//! Invariants: `build_user_view` computes roles, permissions, assignments, overrides, and login
//! identities in a single pass without redundant DB reads; `UserView.identities` filters out
//! non-login provider token rows such as `mdblist`.

use std::collections::{BTreeSet, HashMap};

use chrono::Utc;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use serde_json::{Value, json};

use marquee_db::PgLockExt;
use marquee_db::entities::{
    role_permissions, roles, user_identities, user_permission_overrides, user_roles, users,
};
use marquee_domain::{
    PermissionEffect, RoleId, UserId, UserIdentityId,
    permissions::{PermissionOverride, RolePolicy, compute_effective_permissions, is_login_identity_provider},
};

use crate::error::CoreError;

use super::{
    IamService, MAX_PREFERENCES_JSON_BYTES, PermissionOverrideInput, UserIdentityView,
    UserRoleAssignmentView, UserView,
};

impl IamService {
    /// Builds a `UserView` in a single pass of queries (no duplicate `load_principal_conn` reads).
    pub(super) async fn build_user_view(&self, user: &users::Model) -> Result<UserView, CoreError> {
        let conn = self.db.read().conn();
        let uid: UserId = user
            .id
            .parse()
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Invalid user UUID: {e}")))?;

        let ur_rows = user_roles::Entity::find()
            .filter(user_roles::Column::UserId.eq(&user.id))
            .all(conn)
            .await?;
        let mut unique_rids = BTreeSet::new();
        for ur in &ur_rows {
            unique_rids.insert(ur.role_id);
        }
        let rids: Vec<i64> = unique_rids.into_iter().collect();

        let (role_info_by_id, mut perms_by_role) = if rids.is_empty() {
            (HashMap::new(), HashMap::new())
        } else {
            let role_rows = roles::Entity::find()
                .filter(roles::Column::Id.is_in(rids.clone()))
                .all(conn)
                .await?;
            let role_info: HashMap<i64, (String, bool)> = role_rows
                .into_iter()
                .map(|r| (r.id, (r.name, r.is_system)))
                .collect();
            let rp_rows = role_permissions::Entity::find()
                .filter(role_permissions::Column::RoleId.is_in(rids.clone()))
                .all(conn)
                .await?;
            let mut perms: HashMap<i64, Vec<String>> = HashMap::new();
            for rp in rp_rows {
                perms.entry(rp.role_id).or_default().push(rp.permission);
            }
            (role_info, perms)
        };

        let mut role_names = BTreeSet::new();
        let mut role_policies = Vec::with_capacity(rids.len());
        for rid in &rids {
            if let Some((name, is_system)) = role_info_by_id.get(rid) {
                role_names.insert(name.clone());
                role_policies.push(RolePolicy {
                    name: name.clone(),
                    is_system: *is_system,
                    permissions: perms_by_role.remove(rid).unwrap_or_default(),
                });
            }
        }

        let mut role_assignments: Vec<UserRoleAssignmentView> = ur_rows
            .into_iter()
            .filter_map(|ur| {
                role_info_by_id
                    .get(&ur.role_id)
                    .map(|(name, _)| UserRoleAssignmentView {
                        role_id: RoleId::new(ur.role_id),
                        role_name: name.clone(),
                        source: ur.source,
                    })
            })
            .collect();
        role_assignments.sort_by(|a, b| {
            a.role_name
                .cmp(&b.role_name)
                .then_with(|| a.source.cmp(&b.source))
        });

        let ov_rows = user_permission_overrides::Entity::find()
            .filter(user_permission_overrides::Column::UserId.eq(&user.id))
            .order_by_asc(user_permission_overrides::Column::Permission)
            .all(conn)
            .await?;
        let overrides: Vec<PermissionOverrideInput> = ov_rows
            .into_iter()
            .filter_map(|o| {
                o.effect
                    .parse::<PermissionEffect>()
                    .ok()
                    .map(|effect| PermissionOverrideInput {
                        permission: o.permission,
                        effect,
                    })
            })
            .collect();
        let domain_overrides: Vec<PermissionOverride> = overrides
            .iter()
            .map(|ov| PermissionOverride {
                permission: ov.permission.clone(),
                effect: ov.effect,
            })
            .collect();
        let effective_perms = compute_effective_permissions(&role_policies, &domain_overrides);

        let id_rows = user_identities::Entity::find()
            .filter(user_identities::Column::UserId.eq(&user.id))
            .order_by_asc(user_identities::Column::Id)
            .all(conn)
            .await?;
        // Filter out non-login token rows such as `mdblist` (FED-01).
        let identities = id_rows
            .into_iter()
            .filter(|r| is_login_identity_provider(&r.provider))
            .map(|r| UserIdentityView {
                id: UserIdentityId::new(r.id),
                provider: r.provider,
                provider_issuer: (!r.provider_issuer.trim().is_empty()).then_some(r.provider_issuer),
                provider_subject: r.provider_subject,
                created_at: r.created_at.with_timezone(&Utc),
            })
            .collect();

        Ok(UserView {
            id: uid,
            username: user.username.clone(),
            email: user.email.clone(),
            disabled: user.disabled,
            has_local_password: user
                .password_hash
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            roles: role_names.into_iter().collect(),
            role_assignments,
            permissions: effective_perms,
            overrides,
            identities,
            created_at: user.created_at.with_timezone(&Utc),
            updated_at: user.updated_at.with_timezone(&Utc),
        })
    }

    pub async fn list_users(&self) -> Result<Vec<UserView>, CoreError> {
        let conn = self.db.read().conn();
        let rows = users::Entity::find()
            .order_by_asc(users::Column::Username)
            .all(conn)
            .await?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }

        // Batch-load all roles, permissions, overrides, and login identities in 5 constant queries.
        let all_roles = roles::Entity::find().all(conn).await?;
        let role_info_by_id: HashMap<i64, (String, bool)> = all_roles
            .into_iter()
            .map(|r| (r.id, (r.name, r.is_system)))
            .collect();

        let all_role_perms = role_permissions::Entity::find().all(conn).await?;
        let mut perms_by_role: HashMap<i64, Vec<String>> = HashMap::new();
        for rp in all_role_perms {
            perms_by_role
                .entry(rp.role_id)
                .or_default()
                .push(rp.permission);
        }

        let all_user_roles = user_roles::Entity::find().all(conn).await?;
        let mut roles_by_user: HashMap<String, BTreeSet<i64>> = HashMap::new();
        let mut assignments_by_user: HashMap<String, Vec<UserRoleAssignmentView>> = HashMap::new();
        for ur in all_user_roles {
            roles_by_user
                .entry(ur.user_id.clone())
                .or_default()
                .insert(ur.role_id);
            if let Some((name, _)) = role_info_by_id.get(&ur.role_id) {
                assignments_by_user
                    .entry(ur.user_id)
                    .or_default()
                    .push(UserRoleAssignmentView {
                        role_id: RoleId::new(ur.role_id),
                        role_name: name.clone(),
                        source: ur.source,
                    });
            }
        }

        let all_overrides = user_permission_overrides::Entity::find()
            .order_by_asc(user_permission_overrides::Column::Permission)
            .all(conn)
            .await?;
        let mut overrides_by_user: HashMap<String, Vec<PermissionOverrideInput>> = HashMap::new();
        for o in all_overrides {
            if let Ok(effect) = o.effect.parse::<PermissionEffect>() {
                overrides_by_user
                    .entry(o.user_id)
                    .or_default()
                    .push(PermissionOverrideInput {
                        permission: o.permission,
                        effect,
                    });
            }
        }

        let all_identities = user_identities::Entity::find()
            .order_by_asc(user_identities::Column::Id)
            .all(conn)
            .await?;
        let mut identities_by_user: HashMap<String, Vec<UserIdentityView>> = HashMap::new();
        for r in all_identities {
            if !is_login_identity_provider(&r.provider) {
                continue;
            }
            identities_by_user
                .entry(r.user_id)
                .or_default()
                .push(UserIdentityView {
                    id: UserIdentityId::new(r.id),
                    provider: r.provider,
                    provider_issuer: (!r.provider_issuer.trim().is_empty())
                        .then_some(r.provider_issuer),
                    provider_subject: r.provider_subject,
                    created_at: r.created_at.with_timezone(&Utc),
                });
        }

        let mut out = Vec::with_capacity(rows.len());
        for user in rows {
            let uid: UserId = user
                .id
                .parse()
                .map_err(|e| CoreError::Internal(anyhow::anyhow!("Invalid user UUID: {e}")))?;
            let rids = roles_by_user.remove(&user.id).unwrap_or_default();
            let mut role_names = BTreeSet::new();
            let mut role_policies = Vec::with_capacity(rids.len());
            for rid in rids {
                if let Some((name, is_system)) = role_info_by_id.get(&rid) {
                    role_names.insert(name.clone());
                    role_policies.push(RolePolicy {
                        name: name.clone(),
                        is_system: *is_system,
                        permissions: perms_by_role.get(&rid).cloned().unwrap_or_default(),
                    });
                }
            }
            let mut role_assignments = assignments_by_user.remove(&user.id).unwrap_or_default();
            role_assignments.sort_by(|a, b| {
                a.role_name
                    .cmp(&b.role_name)
                    .then_with(|| a.source.cmp(&b.source))
            });
            let overrides = overrides_by_user.remove(&user.id).unwrap_or_default();
            let domain_overrides: Vec<PermissionOverride> = overrides
                .iter()
                .map(|ov| PermissionOverride {
                    permission: ov.permission.clone(),
                    effect: ov.effect,
                })
                .collect();
            let effective_perms = compute_effective_permissions(&role_policies, &domain_overrides);
            let identities = identities_by_user.remove(&user.id).unwrap_or_default();
            out.push(UserView {
                id: uid,
                username: user.username,
                email: user.email,
                disabled: user.disabled,
                has_local_password: user
                    .password_hash
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()),
                roles: role_names.into_iter().collect(),
                role_assignments,
                permissions: effective_perms,
                overrides,
                identities,
                created_at: user.created_at.with_timezone(&Utc),
                updated_at: user.updated_at.with_timezone(&Utc),
            });
        }
        Ok(out)
    }

    pub async fn get_user(&self, id: UserId) -> Result<UserView, CoreError> {
        let user = users::Entity::find_by_id(id.to_string())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("User {id} not found")))?;
        self.build_user_view(&user).await
    }

    pub async fn get_user_preferences(&self, id: UserId) -> Result<Value, CoreError> {
        let user = users::Entity::find_by_id(id.to_string())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("User {id} not found")))?;
        Ok(serde_json::from_str(&user.preferences_json).unwrap_or_else(|_| json!({})))
    }

    pub async fn update_user_preferences(
        &self,
        id: UserId,
        prefs: Value,
    ) -> Result<Value, CoreError> {
        let Some(incoming) = prefs.as_object().cloned() else {
            return Err(CoreError::validation(
                "User preferences must be a JSON object",
                Some("preferences"),
            ));
        };
        let now = Utc::now().fixed_offset();
        let uid_str = id.to_string();
        let merged = self
            .db
            .write_tx_retry(|tx| {
                let uid_str = uid_str.clone();
                let incoming = incoming.clone();
                Box::pin(async move {
                    let user = users::Entity::find_by_id(&uid_str)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("User {id} not found")))?;
                    let mut map = serde_json::from_str::<serde_json::Map<String, Value>>(
                        &user.preferences_json,
                    )
                    .unwrap_or_default();
                    for (k, v) in incoming {
                        if v.is_null() {
                            map.remove(&k);
                        } else {
                            map.insert(k, v);
                        }
                    }
                    let merged_val = Value::Object(map);
                    let raw = serde_json::to_string(&merged_val).map_err(|e| {
                        CoreError::Internal(anyhow::anyhow!("Failed serializing prefs: {e}"))
                    })?;
                    if raw.len() > MAX_PREFERENCES_JSON_BYTES {
                        return Err(CoreError::validation(
                            format!(
                                "Preferences JSON must not exceed {MAX_PREFERENCES_JSON_BYTES} bytes"
                            ),
                            Some("preferences"),
                        ));
                    }
                    let mut am: users::ActiveModel = user.into();
                    am.preferences_json = Set(raw);
                    am.updated_at = Set(now);
                    am.update(tx).await?;
                    Ok::<Value, CoreError>(merged_val)
                })
            })
            .await?;
        Ok(merged)
    }
}
