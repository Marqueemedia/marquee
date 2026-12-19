use std::collections::{BTreeSet, HashMap};

use chrono::Utc;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use serde_json::json;

use marquee_db::entities::{role_permissions, roles};
use marquee_domain::{
    RoleId, UserId,
    permissions::{
        ALL_PERMISSIONS, RolePolicy, expand_role_permissions, is_builtin_role_case_insensitive,
    },
};

use crate::auth::{AuditContext, record_audit_tx};
use crate::error::{CoreError, is_unique_violation};

use super::users::{ensure_perms_subset, resolve_actor_permissions_tx};
use super::{IamService, RoleView, SaveRoleInput};

const MAX_ROLE_NAME_LEN: usize = 64;
const MAX_ROLE_DESC_LEN: usize = 512;

fn validate_role_name(raw: &str) -> Result<String, CoreError> {
    let name = raw.trim();
    if name.is_empty() || name.len() > MAX_ROLE_NAME_LEN {
        return Err(CoreError::validation(
            format!("Role name must be between 1 and {MAX_ROLE_NAME_LEN} characters"),
            Some("name"),
        ));
    }
    if name.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Role name must not contain control characters",
            Some("name"),
        ));
    }
    Ok(name.to_string())
}

fn normalize_role_description(raw: Option<&str>) -> Result<String, CoreError> {
    let trimmed = raw.map(str::trim).unwrap_or("");
    if trimmed.len() > MAX_ROLE_DESC_LEN {
        return Err(CoreError::validation(
            format!("Role description must not exceed {MAX_ROLE_DESC_LEN} characters"),
            Some("description"),
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_permissions(perms: &[String]) -> Result<Vec<String>, CoreError> {
    let mut out = BTreeSet::new();
    for p in perms {
        let trimmed = p.trim();
        if !ALL_PERMISSIONS.contains(&trimmed) {
            return Err(CoreError::validation(
                format!("Unknown permission '{trimmed}'"),
                Some("permissions"),
            ));
        }
        out.insert(trimmed.to_string());
    }
    Ok(out.into_iter().collect())
}

impl IamService {
    pub async fn list_roles(&self) -> Result<Vec<RoleView>, CoreError> {
        let conn = self.db.read().conn();
        let role_rows = roles::Entity::find()
            .order_by_asc(roles::Column::Id)
            .all(conn)
            .await?;
        let perm_rows = role_permissions::Entity::find().all(conn).await?;
        let mut perm_map: HashMap<i64, Vec<String>> = HashMap::new();
        for p in perm_rows {
            perm_map.entry(p.role_id).or_default().push(p.permission);
        }
        Ok(role_rows
            .into_iter()
            .map(|r| {
                let mut perms = perm_map.remove(&r.id).unwrap_or_default();
                perms.sort();
                RoleView {
                    id: RoleId::new(r.id),
                    name: r.name,
                    description: if r.description.is_empty() {
                        None
                    } else {
                        Some(r.description)
                    },
                    is_system: r.is_system,
                    permissions: perms,
                    created_at: r.created_at.with_timezone(&Utc),
                    updated_at: r.updated_at.with_timezone(&Utc),
                }
            })
            .collect())
    }

    pub async fn create_role(
        &self,
        input: SaveRoleInput,
        actor_id: Option<UserId>,
        audit: AuditContext,
    ) -> Result<RoleView, CoreError> {
        self.create_role_with_actor_permissions(input, actor_id, None, audit)
            .await
    }

    pub async fn create_role_with_actor_permissions(
        &self,
        input: SaveRoleInput,
        actor_id: Option<UserId>,
        actor_permissions: Option<&BTreeSet<String>>,
        audit: AuditContext,
    ) -> Result<RoleView, CoreError> {
        let name = validate_role_name(&input.name)?;
        if is_builtin_role_case_insensitive(&name) {
            return Err(CoreError::Conflict(format!(
                "Role name '{name}' conflicts with a built-in role"
            )));
        }
        let description = normalize_role_description(input.description.as_deref())?;
        let perms = validate_permissions(&input.permissions)?;
        let now = Utc::now().fixed_offset();
        let actor_str = actor_id.map(|u| u.to_string());
        let actor_perms_cap = actor_permissions.cloned();

        let saved = self
            .db
            .write_tx(|tx| {
                let name = name.clone();
                let description = description.clone();
                let perms = perms.clone();
                let actor_str = actor_str.clone();
                let actor_perms_cap = actor_perms_cap.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    if let Some(actor_perms) =
                        resolve_actor_permissions_tx(tx, actor_id, actor_perms_cap.as_ref()).await?
                    {
                        let requested: BTreeSet<String> = perms.iter().cloned().collect();
                        ensure_perms_subset(
                            &actor_perms,
                            &requested,
                            "Cannot create a role with permissions you do not hold",
                        )?;
                    }
                    let row = roles::ActiveModel {
                        name: Set(name.clone()),
                        description: Set(description),
                        is_system: Set(false),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict("A role with this name already exists".into())
                        } else {
                            CoreError::from(e)
                        }
                    })?;
                    for p in &perms {
                        role_permissions::ActiveModel {
                            role_id: Set(row.id),
                            permission: Set(p.clone()),
                        }
                        .insert(tx)
                        .await?;
                    }
                    record_audit_tx(
                        tx,
                        actor_str.as_deref(),
                        "iam.role_created",
                        None,
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({ "role_id": row.id, "role_name": name, "permissions": perms })),
                    )
                    .await?;
                    Ok::<_, CoreError>(row)
                })
            })
            .await?;

        Ok(RoleView {
            id: RoleId::new(saved.id),
            name: saved.name,
            description: if saved.description.is_empty() {
                None
            } else {
                Some(saved.description)
            },
            is_system: saved.is_system,
            permissions: perms,
            created_at: saved.created_at.with_timezone(&Utc),
            updated_at: saved.updated_at.with_timezone(&Utc),
        })
    }

    pub async fn update_role(
        &self,
        id: RoleId,
        input: SaveRoleInput,
        actor_id: Option<UserId>,
        audit: AuditContext,
    ) -> Result<RoleView, CoreError> {
        self.update_role_with_actor_permissions(id, input, actor_id, None, audit)
            .await
    }

    pub async fn update_role_with_actor_permissions(
        &self,
        id: RoleId,
        input: SaveRoleInput,
        actor_id: Option<UserId>,
        actor_permissions: Option<&BTreeSet<String>>,
        audit: AuditContext,
    ) -> Result<RoleView, CoreError> {
        let name = validate_role_name(&input.name)?;
        let description = normalize_role_description(input.description.as_deref())?;
        let perms = validate_permissions(&input.permissions)?;
        let now = Utc::now().fixed_offset();
        let actor_str = actor_id.map(|u| u.to_string());
        let actor_perms_cap = actor_permissions.cloned();

        let saved = self
            .db
            .write_tx(|tx| {
                let name = name.clone();
                let description = description.clone();
                let perms = perms.clone();
                let actor_str = actor_str.clone();
                let actor_perms_cap = actor_perms_cap.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    let existing = roles::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("Role {id} not found")))?;
                    if existing.is_system {
                        return Err(CoreError::Conflict(
                            "System roles cannot be modified".to_string(),
                        ));
                    }
                    if let Some(actor_perms) =
                        resolve_actor_permissions_tx(tx, actor_id, actor_perms_cap.as_ref()).await?
                    {
                        let existing_perm_rows: Vec<String> = role_permissions::Entity::find()
                            .filter(role_permissions::Column::RoleId.eq(existing.id))
                            .all(tx)
                            .await?
                            .into_iter()
                            .map(|rp| rp.permission)
                            .collect();
                        let existing_expanded = expand_role_permissions(&RolePolicy {
                            name: existing.name.clone(),
                            is_system: existing.is_system,
                            permissions: existing_perm_rows,
                        });
                        ensure_perms_subset(
                            &actor_perms,
                            &existing_expanded,
                            "Cannot modify a role that grants permissions you do not hold",
                        )?;
                        let requested: BTreeSet<String> = perms.iter().cloned().collect();
                        ensure_perms_subset(
                            &actor_perms,
                            &requested,
                            "Cannot assign permissions to a role that you do not hold",
                        )?;
                    }
                    if marquee_domain::permissions::is_builtin_role(&existing.name) {
                        if existing.name != name {
                            return Err(CoreError::Conflict(
                                "Built-in roles cannot be renamed".to_string(),
                            ));
                        }
                    } else if is_builtin_role_case_insensitive(&name) {
                        return Err(CoreError::Conflict(format!(
                            "Role name '{name}' conflicts with a built-in role"
                        )));
                    }
                    let mut am: roles::ActiveModel = existing.into();
                    am.name = Set(name.clone());
                    am.description = Set(description);
                    am.updated_at = Set(now);
                    let row = am.update(tx).await.map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict("A role with this name already exists".into())
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    role_permissions::Entity::delete_many()
                        .filter(role_permissions::Column::RoleId.eq(row.id))
                        .exec(tx)
                        .await?;
                    for p in &perms {
                        role_permissions::ActiveModel {
                            role_id: Set(row.id),
                            permission: Set(p.clone()),
                        }
                        .insert(tx)
                        .await?;
                    }
                    record_audit_tx(
                        tx,
                        actor_str.as_deref(),
                        "iam.role_updated",
                        None,
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({ "role_id": row.id, "role_name": name, "permissions": perms })),
                    )
                    .await?;
                    Ok::<_, CoreError>(row)
                })
            })
            .await?;

        self.auth.sessions().invalidate_all().await;

        Ok(RoleView {
            id: RoleId::new(saved.id),
            name: saved.name,
            description: if saved.description.is_empty() {
                None
            } else {
                Some(saved.description)
            },
            is_system: saved.is_system,
            permissions: perms,
            created_at: saved.created_at.with_timezone(&Utc),
            updated_at: saved.updated_at.with_timezone(&Utc),
        })
    }

    pub async fn delete_role(
        &self,
        id: RoleId,
        actor_id: Option<UserId>,
        audit: AuditContext,
    ) -> Result<(), CoreError> {
        self.delete_role_with_actor_permissions(id, actor_id, None, audit)
            .await
    }

    pub async fn delete_role_with_actor_permissions(
        &self,
        id: RoleId,
        actor_id: Option<UserId>,
        actor_permissions: Option<&BTreeSet<String>>,
        audit: AuditContext,
    ) -> Result<(), CoreError> {
        let actor_str = actor_id.map(|u| u.to_string());
        let actor_perms_cap = actor_permissions.cloned();
        self.db
            .write_tx(|tx| {
                let actor_str = actor_str.clone();
                let actor_perms_cap = actor_perms_cap.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    let existing = roles::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("Role {id} not found")))?;
                    if existing.is_system
                        || marquee_domain::permissions::is_builtin_role(&existing.name)
                    {
                        return Err(CoreError::Conflict(
                            "Built-in and system roles cannot be deleted".to_string(),
                        ));
                    }
                    if let Some(actor_perms) =
                        resolve_actor_permissions_tx(tx, actor_id, actor_perms_cap.as_ref()).await?
                    {
                        let existing_perm_rows: Vec<String> = role_permissions::Entity::find()
                            .filter(role_permissions::Column::RoleId.eq(existing.id))
                            .all(tx)
                            .await?
                            .into_iter()
                            .map(|rp| rp.permission)
                            .collect();
                        let existing_expanded = expand_role_permissions(&RolePolicy {
                            name: existing.name.clone(),
                            is_system: existing.is_system,
                            permissions: existing_perm_rows,
                        });
                        ensure_perms_subset(
                            &actor_perms,
                            &existing_expanded,
                            "Cannot delete a role that grants permissions you do not hold",
                        )?;
                    }
                    let role_name = existing.name.clone();
                    let now = Utc::now();
                    let role_invites = marquee_db::entities::user_invites::Entity::find()
                        .filter(marquee_db::entities::user_invites::Column::RoleId.eq(id.as_i64()))
                        .all(tx)
                        .await?;
                    let has_active_invite = role_invites.iter().any(|inv| {
                        inv.revoked_at.is_none()
                            && inv
                                .expires_at
                                .is_none_or(|exp| exp.with_timezone(&Utc) > now)
                            && inv.max_uses.is_none_or(|m| inv.uses_count < m)
                    });
                    if has_active_invite {
                        return Err(CoreError::Conflict(
                            "Cannot delete role while active invites reference it. Revoke those invites first."
                                .to_string(),
                        ));
                    }
                    if !role_invites.is_empty() {
                        marquee_db::entities::user_invites::Entity::delete_many()
                            .filter(
                                marquee_db::entities::user_invites::Column::RoleId.eq(id.as_i64()),
                            )
                            .exec(tx)
                            .await?;
                    }
                    roles::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await
                        .map_err(|e| {
                            if crate::error::is_foreign_key_violation(&e) {
                                CoreError::Conflict(
                                    "Cannot delete role because it is still referenced by existing records"
                                        .to_string(),
                                )
                            } else {
                                CoreError::from(e)
                            }
                        })?;
                    record_audit_tx(
                        tx,
                        actor_str.as_deref(),
                        "iam.role_deleted",
                        None,
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({ "role_id": id.as_i64(), "role_name": role_name })),
                    )
                    .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await?;
        self.auth.sessions().invalidate_all().await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_name_and_builtin_collision_checks() {
        assert_eq!(validate_role_name("  MediaOps  ").unwrap(), "MediaOps");
        assert!(validate_role_name("   ").is_err());
        assert!(validate_role_name("bad\nname").is_err());
        assert!(is_builtin_role_case_insensitive("admin"));
        assert!(is_builtin_role_case_insensitive("VIEWER"));
        assert!(!is_builtin_role_case_insensitive("CustomRole"));
    }

    #[test]
    fn validate_permissions_dedups_and_rejects_unknown() {
        let perms = validate_permissions(&[
            " library.view ".to_string(),
            "library.view".to_string(),
            "queue.view".to_string(),
        ])
        .unwrap();
        assert_eq!(perms, vec!["library.view", "queue.view"]);
        assert!(validate_permissions(&["not.a.perm".to_string()]).is_err());
    }
}
