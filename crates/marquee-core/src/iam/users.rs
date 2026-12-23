//! IAM user CRUD, permission override management, and live-DB anti-escalation helpers.
//!
//! Owns `list_users`, `get_user`, `create_user`, `update_user`, `delete_user`,
//! `set_user_permission_overrides`, and user UI preferences.
//! Does *not* own role CRUD (`iam::roles`) or session/identity revocation (`iam::sessions_audit`).
//! Invariants: requires effective system `Admin` whenever assigning `is_system` roles or mutating
//! system `Admin` users; preserves IdP-synced (`source NOT IN ('manual','local','invite')`) role
//! rows across manual edits; rejects self-delete/self-disable (`409`); rejects ghost `Deny`
//! overrides on system `Admin`; filters non-login providers out of `UserView.identities`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, Set,
};
use serde_json::{Value, json};

use marquee_db::entities::{
    role_permissions, roles, sessions, user_identities, user_permission_overrides, user_roles,
    users,
};
use marquee_domain::{
    PermissionEffect, RoleId, UserId, UserIdentityId,
    permissions::{
        ALL_PERMISSIONS, PermissionOverride, ROLE_ADMIN, RolePolicy, compute_effective_permissions,
        is_login_identity_provider,
    },
};

use crate::auth::{
    AuditContext, AuthPrincipal, ensure_not_last_admin, find_user_by_username_ci,
    load_principal_conn, normalize_and_validate_email, record_audit_tx, validate_username,
};
use crate::error::{CoreError, is_unique_violation};

use super::{
    CreateUserInput, IamService, MAX_PREFERENCES_JSON_BYTES, PermissionOverrideInput,
    UpdateUserInput, UserIdentityView, UserRoleAssignmentView, UserView,
};

const MANUAL_ROLE_SOURCES: [&str; 3] = ["manual", "local", "invite"];

/// Live DB snapshot of the acting user's effective permissions and system-Admin status.
pub(crate) struct ResolvedActor {
    pub permissions: BTreeSet<String>,
    pub is_effective_admin: bool,
}

/// Verify all requested role IDs exist and return their `roles::Model` rows.
async fn fetch_and_verify_roles_tx(
    tx: &DatabaseTransaction,
    role_ids: &[i64],
) -> Result<Vec<roles::Model>, CoreError> {
    if role_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = roles::Entity::find()
        .filter(roles::Column::Id.is_in(role_ids.to_vec()))
        .all(tx)
        .await?;
    let found: HashSet<i64> = rows.iter().map(|r| r.id).collect();
    for rid in role_ids {
        if !found.contains(rid) {
            return Err(CoreError::validation(
                format!("Role {rid} does not exist"),
                Some("role_ids"),
            ));
        }
    }
    Ok(rows)
}

/// Resolve the acting principal's live DB permissions and effective system-Admin status inside
/// the write transaction (IAM-01).
///
/// When `actor_id` is `Some`, reloads live DB permissions (rejecting missing or disabled actors)
/// and intersects with `actor_permissions_cap` when provided (e.g. scoped API keys).
/// An actor is an effective system Admin only when they hold `ROLE_ADMIN` in the DB and are NOT
/// constrained by a narrower permission cap.
pub(crate) async fn resolve_actor_context_tx(
    tx: &DatabaseTransaction,
    actor_id: Option<UserId>,
    actor_permissions_cap: Option<&BTreeSet<String>>,
) -> Result<Option<ResolvedActor>, CoreError> {
    match actor_id {
        Some(aid) => {
            let actor_user = users::Entity::find_by_id(aid.to_string())
                .one(tx)
                .await?
                .ok_or_else(|| CoreError::Forbidden("Acting user does not exist".into()))?;
            if actor_user.disabled {
                return Err(CoreError::Forbidden("Acting user is disabled".into()));
            }
            let principal = load_principal_conn(tx, &actor_user).await?;
            let holds_admin_role = principal.roles.iter().any(|r| r == ROLE_ADMIN);
            let mut perms = principal.permissions;
            let mut capped_narrower = false;
            if let Some(cap) = actor_permissions_cap {
                let before_len = perms.len();
                perms.retain(|p| cap.contains(p));
                if perms.len() < before_len {
                    capped_narrower = true;
                }
            }
            Ok(Some(ResolvedActor {
                permissions: perms,
                is_effective_admin: holds_admin_role && !capped_narrower,
            }))
        }
        None => Ok(actor_permissions_cap.map(|cap| ResolvedActor {
            permissions: cap.clone(),
            is_effective_admin: false,
        })),
    }
}

/// Convenience wrapper returning only the resolved permission set for callers that do not
/// need `is_effective_admin`.
pub(crate) async fn resolve_actor_permissions_tx(
    tx: &DatabaseTransaction,
    actor_id: Option<UserId>,
    actor_permissions_cap: Option<&BTreeSet<String>>,
) -> Result<Option<BTreeSet<String>>, CoreError> {
    Ok(resolve_actor_context_tx(tx, actor_id, actor_permissions_cap)
        .await?
        .map(|ctx| ctx.permissions))
}

pub(crate) fn ensure_perms_subset(
    actor_perms: &BTreeSet<String>,
    required: &BTreeSet<String>,
    message: &str,
) -> Result<(), CoreError> {
    if required.iter().any(|p| !actor_perms.contains(p)) {
        return Err(CoreError::Forbidden(message.to_string()));
    }
    Ok(())
}

pub(crate) fn principal_is_system_admin(principal: &AuthPrincipal) -> bool {
    principal.roles.iter().any(|r| r == ROLE_ADMIN)
}

async fn load_role_policies_conn<C: sea_orm::ConnectionTrait>(
    conn: &C,
    role_ids: &[i64],
) -> Result<Vec<RolePolicy>, CoreError> {
    if role_ids.is_empty() {
        return Ok(Vec::new());
    }
    let role_rows = roles::Entity::find()
        .filter(roles::Column::Id.is_in(role_ids.to_vec()))
        .all(conn)
        .await?;
    let perm_rows = role_permissions::Entity::find()
        .filter(role_permissions::Column::RoleId.is_in(role_ids.to_vec()))
        .all(conn)
        .await?;
    let mut perms_by_role: HashMap<i64, Vec<String>> = HashMap::new();
    for rp in perm_rows {
        perms_by_role
            .entry(rp.role_id)
            .or_default()
            .push(rp.permission);
    }
    Ok(role_rows
        .into_iter()
        .map(|r| RolePolicy {
            name: r.name,
            is_system: r.is_system,
            permissions: perms_by_role.remove(&r.id).unwrap_or_default(),
        })
        .collect())
}

async fn load_role_policies_tx(
    tx: &DatabaseTransaction,
    role_ids: &[i64],
) -> Result<Vec<RolePolicy>, CoreError> {
    load_role_policies_conn(tx, role_ids).await
}

pub(crate) async fn load_roles_effective_permissions_conn<C: sea_orm::ConnectionTrait>(
    conn: &C,
    role_ids: &[i64],
) -> Result<BTreeSet<String>, CoreError> {
    let policies = load_role_policies_conn(conn, role_ids).await?;
    Ok(compute_effective_permissions(&policies, &[]))
}

async fn load_roles_effective_permissions_tx(
    tx: &DatabaseTransaction,
    role_ids: &[i64],
) -> Result<BTreeSet<String>, CoreError> {
    load_roles_effective_permissions_conn(tx, role_ids).await
}

impl IamService {
    async fn build_user_view(&self, user: &users::Model) -> Result<UserView, CoreError> {
        let conn = self.db.read().conn();
        let principal = load_principal_conn(conn, user).await?;
        let ur_rows = user_roles::Entity::find()
            .filter(user_roles::Column::UserId.eq(&user.id))
            .all(conn)
            .await?;
        let rids: Vec<i64> = ur_rows.iter().map(|ur| ur.role_id).collect();
        let role_names_by_id: HashMap<i64, String> = if rids.is_empty() {
            HashMap::new()
        } else {
            roles::Entity::find()
                .filter(roles::Column::Id.is_in(rids))
                .all(conn)
                .await?
                .into_iter()
                .map(|r| (r.id, r.name))
                .collect()
        };
        let mut role_assignments: Vec<UserRoleAssignmentView> = ur_rows
            .into_iter()
            .filter_map(|ur| {
                role_names_by_id
                    .get(&ur.role_id)
                    .map(|name| UserRoleAssignmentView {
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
        let overrides = ov_rows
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
            id: principal.user_id,
            username: user.username.clone(),
            email: user.email.clone(),
            disabled: user.disabled,
            has_local_password: user
                .password_hash
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            roles: principal.roles,
            role_assignments,
            permissions: principal.permissions,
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

    pub async fn create_user(
        &self,
        input: CreateUserInput,
        actor_id: Option<UserId>,
        audit: AuditContext,
    ) -> Result<UserView, CoreError> {
        self.create_user_with_actor_permissions(input, actor_id, None, audit)
            .await
    }

    pub async fn create_user_with_actor_permissions(
        &self,
        input: CreateUserInput,
        actor_id: Option<UserId>,
        actor_permissions: Option<&BTreeSet<String>>,
        audit: AuditContext,
    ) -> Result<UserView, CoreError> {
        let username = validate_username(&input.username, "username")?;
        let email = normalize_and_validate_email(input.email.as_deref(), "email")?;
        let password_hash = match input.password.as_deref().filter(|s| !s.is_empty()) {
            Some(pw) => Some(self.auth.hash_password_for_user(pw).await?),
            None => None,
        };
        let new_id = UserId::new_v7();
        let now = Utc::now().fixed_offset();
        let mut seen_roles = BTreeSet::new();
        let role_ids: Vec<i64> = input
            .role_ids
            .into_iter()
            .map(|r| r.as_i64())
            .filter(|rid| seen_roles.insert(*rid))
            .collect();
        let actor_str = actor_id.map(|u| u.to_string());
        let actor_perms_cap = actor_permissions.cloned();

        let saved = self
            .db
            .write_tx(|tx| {
                let username = username.clone();
                let email = email.clone();
                let password_hash = password_hash.clone();
                let role_ids = role_ids.clone();
                let actor_str = actor_str.clone();
                let actor_perms_cap = actor_perms_cap.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    let target_roles = fetch_and_verify_roles_tx(tx, &role_ids).await?;
                    if let Some(actor) =
                        resolve_actor_context_tx(tx, actor_id, actor_perms_cap.as_ref()).await?
                    {
                        if !actor.permissions.contains("system.users") {
                            return Err(CoreError::Forbidden(
                                "Missing required permission 'system.users'".to_string(),
                            ));
                        }
                        if target_roles.iter().any(|r| r.is_system) && !actor.is_effective_admin {
                            return Err(CoreError::Forbidden(
                                "Only Admins can assign system roles".to_string(),
                            ));
                        }
                        let assigned_perms =
                            load_roles_effective_permissions_tx(tx, &role_ids).await?;
                        ensure_perms_subset(
                            &actor.permissions,
                            &assigned_perms,
                            "Cannot assign roles granting permissions you do not hold",
                        )?;
                    }

                    if !username.is_ascii()
                        && find_user_by_username_ci(tx, &username).await?.is_some()
                    {
                        return Err(CoreError::Conflict("Username already exists".to_string()));
                    }

                    let row = users::ActiveModel {
                        id: Set(new_id.to_string()),
                        username: Set(username.clone()),
                        email: Set(email),
                        password_hash: Set(password_hash),
                        disabled: Set(input.disabled),
                        preferences_json: Set("{}".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict("Username or email already exists".into())
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    for rid in &role_ids {
                        user_roles::ActiveModel {
                            user_id: Set(row.id.clone()),
                            role_id: Set(*rid),
                            source: Set("manual".to_string()),
                        }
                        .insert(tx)
                        .await?;
                    }

                    record_audit_tx(
                        tx,
                        actor_str.as_deref(),
                        "iam.user_created",
                        None,
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "target_user_id": row.id,
                            "username": username,
                            "role_ids": role_ids,
                            "disabled": input.disabled,
                        })),
                    )
                    .await?;

                    Ok::<_, CoreError>(row)
                })
            })
            .await?;

        self.build_user_view(&saved).await
    }

    pub async fn update_user(
        &self,
        id: UserId,
        input: UpdateUserInput,
        actor_id: Option<UserId>,
        audit: AuditContext,
    ) -> Result<UserView, CoreError> {
        self.update_user_with_actor_permissions(id, input, actor_id, None, audit)
            .await
    }

    pub async fn update_user_with_actor_permissions(
        &self,
        id: UserId,
        input: UpdateUserInput,
        actor_id: Option<UserId>,
        actor_permissions: Option<&BTreeSet<String>>,
        audit: AuditContext,
    ) -> Result<UserView, CoreError> {
        // Prevent an administrator from disabling their own active session (IAM-05).
        if actor_id == Some(id) && input.disabled == Some(true) {
            return Err(CoreError::Conflict(
                "Cannot disable your own account".to_string(),
            ));
        }

        // Validate input upfront before burning Argon2 CPU or acquiring the DB write lock.
        let validated_username = match input.username {
            Some(ref u) => Some(validate_username(u, "username")?),
            None => None,
        };
        let validated_email = match input.email {
            Some(ref email_opt) => {
                Some(normalize_and_validate_email(email_opt.as_deref(), "email")?)
            }
            None => None,
        };
        let deduped_role_ids = input.role_ids.map(|list| {
            let mut seen = BTreeSet::new();
            list.into_iter()
                .map(|r| r.as_i64())
                .filter(|rid| seen.insert(*rid))
                .collect::<Vec<i64>>()
        });
        let new_pw_hash = match input.password.as_deref().filter(|s| !s.is_empty()) {
            Some(pw) => Some(self.auth.hash_password_for_user(pw).await?),
            None => None,
        };
        let now = Utc::now().fixed_offset();
        let actor_str = actor_id.map(|u| u.to_string());
        let actor_perms_cap = actor_permissions.cloned();
        let uid_str = id.to_string();

        let saved = self
            .db
            .write_tx(|tx| {
                let validated_username = validated_username.clone();
                let validated_email = validated_email.clone();
                let deduped_role_ids = deduped_role_ids.clone();
                let audit = audit.clone();
                let input_disabled = input.disabled;
                let new_pw_hash = new_pw_hash.clone();
                let actor_str = actor_str.clone();
                let actor_perms_cap = actor_perms_cap.clone();
                let uid_str = uid_str.clone();
                Box::pin(async move {
                    let existing = users::Entity::find_by_id(&uid_str)
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("User {id} not found")))?;

                    let actor =
                        resolve_actor_context_tx(tx, actor_id, actor_perms_cap.as_ref()).await?;
                    if let Some(ref actor_ctx) = actor {
                        if !actor_ctx.permissions.contains("system.users") {
                            return Err(CoreError::Forbidden(
                                "Missing required permission 'system.users'".to_string(),
                            ));
                        }
                        let target_principal = load_principal_conn(tx, &existing).await?;
                        if principal_is_system_admin(&target_principal)
                            && !actor_ctx.is_effective_admin
                        {
                            return Err(CoreError::Forbidden(
                                "Only Admins can modify a system Admin user".to_string(),
                            ));
                        }
                        ensure_perms_subset(
                            &actor_ctx.permissions,
                            &target_principal.permissions,
                            "Cannot modify a user who holds permissions you do not hold",
                        )?;
                    }

                    let mut promoted_to_admin = false;
                    let mut needs_last_admin_check = input_disabled == Some(true);
                    let mut preserved_idp_role_ids: HashSet<i64> = HashSet::new();
                    if let Some(ref new_roles) = deduped_role_ids {
                        let target_roles = fetch_and_verify_roles_tx(tx, new_roles).await?;
                        if target_roles.iter().any(|r| r.name == ROLE_ADMIN) {
                            promoted_to_admin = true;
                        }
                        if let Some(ref actor_ctx) = actor {
                            if target_roles.iter().any(|r| r.is_system)
                                && !actor_ctx.is_effective_admin
                            {
                                return Err(CoreError::Forbidden(
                                    "Only Admins can assign system roles".to_string(),
                                ));
                            }
                            let assigned_perms =
                                load_roles_effective_permissions_tx(tx, new_roles).await?;
                            ensure_perms_subset(
                                &actor_ctx.permissions,
                                &assigned_perms,
                                "Cannot assign roles granting permissions you do not hold",
                            )?;
                        }
                        // Collect IdP-synced roles that will be preserved across manual updates (IAM-02).
                        let existing_links = user_roles::Entity::find()
                            .filter(user_roles::Column::UserId.eq(&uid_str))
                            .all(tx)
                            .await?;
                        for link in existing_links {
                            if !MANUAL_ROLE_SOURCES.contains(&link.source.as_str()) {
                                preserved_idp_role_ids.insert(link.role_id);
                            }
                        }
                        if !needs_last_admin_check {
                            let admin_role_id = roles::Entity::find()
                                .filter(roles::Column::Name.eq(ROLE_ADMIN))
                                .one(tx)
                                .await?
                                .map(|r| r.id);
                            if let Some(arid) = admin_role_id
                                && !new_roles.contains(&arid)
                                && !preserved_idp_role_ids.contains(&arid)
                            {
                                needs_last_admin_check = true;
                            }
                        }
                    }
                    if needs_last_admin_check {
                        ensure_not_last_admin(tx, id).await?;
                    }

                    if let Some(ref uname) = validated_username
                        && !uname.is_ascii()
                        && let Some(conflict) =
                            crate::auth::find_user_by_username_ci(tx, uname).await?
                        && conflict.id != uid_str
                    {
                        return Err(CoreError::Conflict(
                            "Username or email already exists".into(),
                        ));
                    }

                    let username_changed = validated_username.is_some();
                    let email_changed = validated_email.is_some();
                    let password_changed = new_pw_hash.is_some();
                    let roles_updated = deduped_role_ids.is_some();

                    let mut am: users::ActiveModel = existing.into();
                    if let Some(uname) = validated_username {
                        am.username = Set(uname);
                    }
                    if let Some(email_opt) = validated_email {
                        am.email = Set(email_opt);
                    }
                    let should_revoke_sessions = password_changed || input_disabled == Some(true);
                    if let Some(hash) = new_pw_hash {
                        am.password_hash = Set(Some(hash));
                    }
                    if let Some(dis) = input_disabled {
                        am.disabled = Set(dis);
                    }
                    am.updated_at = Set(now);

                    let updated = am.update(tx).await.map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict("Username or email already exists".into())
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    if should_revoke_sessions {
                        sessions::Entity::delete_many()
                            .filter(sessions::Column::UserId.eq(&uid_str))
                            .exec(tx)
                            .await?;
                    }

                    if let Some(ref new_roles) = deduped_role_ids {
                        // Replace only manual/local/invite role assignments; preserve IdP-synced
                        // (`oidc`, `forward_auth`, etc.) rows without duplicating them into `manual`
                        // rows so future IdP group revocations still take effect cleanly (IAM-02).
                        user_roles::Entity::delete_many()
                            .filter(user_roles::Column::UserId.eq(&uid_str))
                            .filter(user_roles::Column::Source.is_in(MANUAL_ROLE_SOURCES))
                            .exec(tx)
                            .await?;
                        for &rid in new_roles {
                            if preserved_idp_role_ids.contains(&rid) {
                                continue;
                            }
                            user_roles::ActiveModel {
                                user_id: Set(uid_str.clone()),
                                role_id: Set(rid),
                                source: Set("manual".to_string()),
                            }
                            .insert(tx)
                            .await?;
                        }
                        // System Admin unconditionally holds all permissions; prune ghost Deny overrides (IAM-12).
                        if promoted_to_admin {
                            user_permission_overrides::Entity::delete_many()
                                .filter(user_permission_overrides::Column::UserId.eq(&uid_str))
                                .filter(
                                    user_permission_overrides::Column::Effect
                                        .eq(PermissionEffect::Deny.as_str()),
                                )
                                .exec(tx)
                                .await?;
                        }
                    }

                    record_audit_tx(
                        tx,
                        actor_str.as_deref(),
                        "iam.user_updated",
                        None,
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "target_user_id": uid_str,
                            "username": updated.username,
                            "username_changed": username_changed,
                            "email_changed": email_changed,
                            "password_changed": password_changed,
                            "disabled": input_disabled,
                            "roles_updated": roles_updated,
                            "role_ids": deduped_role_ids,
                        })),
                    )
                    .await?;

                    Ok::<_, CoreError>(updated)
                })
            })
            .await?;

        self.auth.sessions().invalidate_user(id).await;
        self.build_user_view(&saved).await
    }

    pub async fn delete_user(
        &self,
        id: UserId,
        actor_id: Option<UserId>,
        audit: AuditContext,
    ) -> Result<(), CoreError> {
        self.delete_user_with_actor_permissions(id, actor_id, None, audit)
            .await
    }

    pub async fn delete_user_with_actor_permissions(
        &self,
        id: UserId,
        actor_id: Option<UserId>,
        actor_permissions: Option<&BTreeSet<String>>,
        audit: AuditContext,
    ) -> Result<(), CoreError> {
        // Reject self-deletion before deleting the user row (avoids fk_audit_logs_user 500, IAM-05).
        if actor_id == Some(id) {
            return Err(CoreError::Conflict(
                "Cannot delete your own account".to_string(),
            ));
        }

        let uid_str = id.to_string();
        let actor_str = actor_id.map(|u| u.to_string());
        let actor_perms_cap = actor_permissions.cloned();
        self.db
            .write_tx(|tx| {
                let uid_str = uid_str.clone();
                let actor_str = actor_str.clone();
                let actor_perms_cap = actor_perms_cap.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    let existing = users::Entity::find_by_id(&uid_str)
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("User {id} not found")))?;
                    let deleted_username = existing.username.clone();
                    if let Some(actor) =
                        resolve_actor_context_tx(tx, actor_id, actor_perms_cap.as_ref()).await?
                    {
                        if !actor.permissions.contains("system.users") {
                            return Err(CoreError::Forbidden(
                                "Missing required permission 'system.users'".to_string(),
                            ));
                        }
                        let target_principal = load_principal_conn(tx, &existing).await?;
                        if principal_is_system_admin(&target_principal) && !actor.is_effective_admin
                        {
                            return Err(CoreError::Forbidden(
                                "Only Admins can delete a system Admin user".to_string(),
                            ));
                        }
                        ensure_perms_subset(
                            &actor.permissions,
                            &target_principal.permissions,
                            "Cannot delete a user who holds permissions you do not hold",
                        )?;
                    }
                    ensure_not_last_admin(tx, id).await?;
                    let res = users::Entity::delete_by_id(&uid_str).exec(tx).await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!("User {id} not found")));
                    }
                    record_audit_tx(
                        tx,
                        actor_str.as_deref(),
                        "iam.user_deleted",
                        None,
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "target_user_id": uid_str,
                            "username": deleted_username,
                        })),
                    )
                    .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await?;
        self.auth.sessions().invalidate_user(id).await;
        Ok(())
    }

    pub async fn set_user_permission_overrides(
        &self,
        id: UserId,
        overrides: Vec<PermissionOverrideInput>,
        actor_id: Option<UserId>,
        audit: AuditContext,
    ) -> Result<UserView, CoreError> {
        self.set_user_permission_overrides_with_actor_permissions(
            id, overrides, actor_id, None, audit,
        )
        .await
    }

    pub async fn set_user_permission_overrides_with_actor_permissions(
        &self,
        id: UserId,
        overrides: Vec<PermissionOverrideInput>,
        actor_id: Option<UserId>,
        actor_permissions: Option<&BTreeSet<String>>,
        audit: AuditContext,
    ) -> Result<UserView, CoreError> {
        let mut deduped = BTreeMap::new();
        for ov in overrides {
            let trimmed = ov.permission.trim();
            if !ALL_PERMISSIONS.contains(&trimmed) {
                return Err(CoreError::validation(
                    format!("Unknown permission '{trimmed}'"),
                    Some("overrides"),
                ));
            }
            if deduped.insert(trimmed.to_string(), ov.effect).is_some() {
                return Err(CoreError::validation(
                    format!("Duplicate permission override for '{trimmed}'"),
                    Some("overrides"),
                ));
            }
        }
        let has_any_deny = deduped.values().any(|eff| *eff == PermissionEffect::Deny);
        let denies_critical_admin = deduped.iter().any(|(perm, eff)| {
            *eff == PermissionEffect::Deny
                && matches!(perm.as_str(), "system.users" | "system.settings")
        });
        let overrides: Vec<PermissionOverrideInput> = deduped
            .into_iter()
            .map(|(permission, effect)| PermissionOverrideInput { permission, effect })
            .collect();
        let uid_str = id.to_string();
        let actor_str = actor_id.map(|u| u.to_string());
        let actor_perms_cap = actor_permissions.cloned();
        self.db
            .write_tx(|tx| {
                let uid_str = uid_str.clone();
                let actor_str = actor_str.clone();
                let actor_perms_cap = actor_perms_cap.clone();
                let overrides = overrides.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    let existing = users::Entity::find_by_id(&uid_str)
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("User {id} not found")))?;
                    let target_principal = load_principal_conn(tx, &existing).await?;
                    let target_is_admin = principal_is_system_admin(&target_principal);

                    // System Admin unconditionally holds all permissions; reject ghost Deny rows (IAM-12).
                    if target_is_admin && has_any_deny {
                        return Err(CoreError::Conflict(
                            "Cannot apply Deny permission overrides to a system Admin user; demote from Admin first"
                                .to_string(),
                        ));
                    }

                    if let Some(actor) =
                        resolve_actor_context_tx(tx, actor_id, actor_perms_cap.as_ref()).await?
                    {
                        if !actor.permissions.contains("system.users") {
                            return Err(CoreError::Forbidden(
                                "Missing required permission 'system.users'".to_string(),
                            ));
                        }
                        if target_is_admin && !actor.is_effective_admin {
                            return Err(CoreError::Forbidden(
                                "Only Admins can modify permission overrides for a system Admin user"
                                    .to_string(),
                            ));
                        }
                        ensure_perms_subset(
                            &actor.permissions,
                            &target_principal.permissions,
                            "Cannot modify permission overrides for a user who holds permissions you do not hold",
                        )?;
                        for ov in &overrides {
                            if ov.effect == PermissionEffect::Grant
                                && !actor.permissions.contains(&ov.permission)
                            {
                                return Err(CoreError::Forbidden(format!(
                                    "Cannot grant permission '{}' that you do not hold",
                                    ov.permission
                                )));
                            }
                        }
                        let target_role_ids: Vec<i64> = user_roles::Entity::find()
                            .filter(user_roles::Column::UserId.eq(&uid_str))
                            .all(tx)
                            .await?
                            .into_iter()
                            .map(|ur| ur.role_id)
                            .collect();
                        let role_policies = load_role_policies_tx(tx, &target_role_ids).await?;
                        let domain_overrides: Vec<PermissionOverride> = overrides
                            .iter()
                            .map(|ov| PermissionOverride {
                                permission: ov.permission.clone(),
                                effect: ov.effect,
                            })
                            .collect();
                        let resulting_perms =
                            compute_effective_permissions(&role_policies, &domain_overrides);
                        ensure_perms_subset(
                            &actor.permissions,
                            &resulting_perms,
                            "Cannot grant permissions you do not hold",
                        )?;
                    }
                    if denies_critical_admin {
                        ensure_not_last_admin(tx, id).await?;
                    }
                    user_permission_overrides::Entity::delete_many()
                        .filter(user_permission_overrides::Column::UserId.eq(&uid_str))
                        .exec(tx)
                        .await?;
                    let mut granted_perms = Vec::new();
                    let mut denied_perms = Vec::new();
                    for ov in overrides {
                        match ov.effect {
                            PermissionEffect::Grant => granted_perms.push(ov.permission.clone()),
                            PermissionEffect::Deny => denied_perms.push(ov.permission.clone()),
                        }
                        user_permission_overrides::ActiveModel {
                            user_id: Set(uid_str.clone()),
                            permission: Set(ov.permission),
                            effect: Set(ov.effect.as_str().to_string()),
                        }
                        .insert(tx)
                        .await?;
                    }
                    record_audit_tx(
                        tx,
                        actor_str.as_deref(),
                        "iam.user_overrides_updated",
                        None,
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "target_user_id": uid_str,
                            "username": existing.username,
                            "grants": granted_perms,
                            "denies": denied_perms,
                        })),
                    )
                    .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await?;
        self.auth.sessions().invalidate_user(id).await;
        self.get_user(id).await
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
        if !prefs.is_object() {
            return Err(CoreError::validation(
                "User preferences must be a JSON object",
                Some("preferences"),
            ));
        }
        let raw = serde_json::to_string(&prefs)
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Failed serializing prefs: {e}")))?;
        if raw.len() > MAX_PREFERENCES_JSON_BYTES {
            return Err(CoreError::validation(
                format!("Preferences JSON must not exceed {MAX_PREFERENCES_JSON_BYTES} bytes"),
                Some("preferences"),
            ));
        }
        let now = Utc::now().fixed_offset();
        let uid_str = id.to_string();
        self.db
            .write_tx(|tx| {
                let uid_str = uid_str.clone();
                let raw = raw.clone();
                Box::pin(async move {
                    let user = users::Entity::find_by_id(&uid_str)
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("User {id} not found")))?;
                    let mut am: users::ActiveModel = user.into();
                    am.preferences_json = Set(raw);
                    am.updated_at = Set(now);
                    am.update(tx).await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await?;
        Ok(prefs)
    }
}
