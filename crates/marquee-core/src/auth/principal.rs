//! Authenticated principal types, policy enforcement, and DB principal loading.
//!
//! Owns `AuthMethod`, `AuthPrincipal`, `ActorContext`, and `load_principal_conn`.
//! Does *not* own session caching (`auth::session_store`) or IAM role mutations (`iam/`).
//! Invariants: `is_effective_admin()` returns `false` for scoped API keys even when all 14
//! permissions are listed; malformed `user_permission_overrides.effect` rows fail closed.

use std::collections::{BTreeSet, HashMap};

use chrono::{DateTime, Utc};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder};
use serde::{Deserialize, Serialize};

use marquee_db::entities::{role_permissions, roles, user_permission_overrides, user_roles, users};
use marquee_domain::permissions::{
    AuthPolicy, Permission, PermissionOverride, ROLE_ADMIN, RolePolicy,
    compute_effective_permissions,
};
use marquee_domain::{ApiKeyId, PermissionEffect, UserId};

use super::AuditContext;
use crate::error::CoreError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    Session,
    DeviceSession,
    ApiKey { scoped: bool },
}

impl AuthMethod {
    /// Returns `true` for interactive human sessions (browser cookie or paired mobile device).
    pub const fn is_interactive_session(self) -> bool {
        matches!(self, Self::Session | Self::DeviceSession)
    }

    /// Returns `true` strictly for browser-cookie web sessions (required for destructive server
    /// recovery actions such as live/staged database restores).
    pub const fn is_web_session(self) -> bool {
        matches!(self, Self::Session)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthPrincipal {
    pub user_id: UserId,
    pub username: String,
    pub email: Option<String>,
    pub roles: Vec<String>,
    pub permissions: BTreeSet<String>,
    pub auth_method: AuthMethod,
    #[serde(default, skip_serializing)]
    pub api_key_id: Option<ApiKeyId>,
    #[serde(default, skip_serializing)]
    pub session_token_hash: Option<String>,
    #[serde(default, skip_serializing)]
    pub session_provider: Option<String>,
    #[serde(default, skip_serializing)]
    pub session_subject: Option<String>,
    #[serde(default, skip_serializing)]
    pub credential_expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing)]
    pub auth_epoch: u64,
}

impl AuthPrincipal {
    pub fn has_permission(&self, perm: &str) -> bool {
        self.permissions.contains(perm)
    }

    pub fn has(&self, perm: Permission) -> bool {
        self.has_permission(perm.as_str())
    }

    /// Returns `true` only when the principal holds the system `Admin` role and is not
    /// constrained by a scoped API key.
    pub fn is_effective_admin(&self) -> bool {
        !matches!(self.auth_method, AuthMethod::ApiKey { scoped: true })
            && self.roles.iter().any(|r| r == ROLE_ADMIN)
    }

    pub fn require_permission(&self, perm: &str) -> Result<(), CoreError> {
        if self.has_permission(perm) {
            Ok(())
        } else {
            Err(CoreError::Forbidden(format!(
                "Missing required permission '{perm}'"
            )))
        }
    }

    pub fn require(&self, perm: Permission) -> Result<(), CoreError> {
        self.require_permission(perm.as_str())
    }

    pub fn require_all(&self, perms: &[Permission]) -> Result<(), CoreError> {
        for &perm in perms {
            self.require(perm)?;
        }
        Ok(())
    }

    pub fn require_any(&self, perms: &[Permission]) -> Result<(), CoreError> {
        if perms.iter().any(|&p| self.has(p)) {
            Ok(())
        } else {
            let names: Vec<&str> = perms.iter().map(|p| p.as_str()).collect();
            Err(CoreError::Forbidden(format!(
                "Missing any of required permissions: {}",
                names.join(", ")
            )))
        }
    }

    /// Enforces an interactive human session (browser cookie or paired mobile device session),
    /// rejecting API keys.
    pub fn require_session(&self) -> Result<(), CoreError> {
        if self.auth_method.is_interactive_session() {
            Ok(())
        } else {
            Err(CoreError::Forbidden(
                "This action requires an interactive session; API keys are not permitted"
                    .to_string(),
            ))
        }
    }

    /// Enforces an interactive session held by an effective system `Admin`.
    pub fn require_admin_session(&self) -> Result<(), CoreError> {
        self.require_session()?;
        if self.is_effective_admin() {
            Ok(())
        } else {
            Err(CoreError::Forbidden(
                "This action requires an interactive Admin session".to_string(),
            ))
        }
    }

    /// Enforces a browser-cookie web session strictly (rejecting both API keys and mobile
    /// `DeviceSession` Bearer tokens).
    pub fn require_web_session(&self) -> Result<(), CoreError> {
        if self.auth_method.is_web_session() {
            Ok(())
        } else {
            Err(CoreError::Forbidden(
                "This action requires an interactive web browser session".to_string(),
            ))
        }
    }

    /// Enforces a browser-cookie web session held by an effective system `Admin`.
    pub fn require_admin_web_session(&self) -> Result<(), CoreError> {
        self.require_web_session()?;
        if self.is_effective_admin() {
            Ok(())
        } else {
            Err(CoreError::Forbidden(
                "This action requires an interactive Admin web browser session".to_string(),
            ))
        }
    }

    /// Evaluates a declarative [`AuthPolicy`] against this principal.
    pub fn enforce(&self, policy: AuthPolicy) -> Result<(), CoreError> {
        match policy {
            AuthPolicy::Public | AuthPolicy::SelfServiceRead => Ok(()),
            AuthPolicy::SelfServiceSession => self.require_session(),
            AuthPolicy::RequireAll(perms) => self.require_all(perms),
            AuthPolicy::RequireAny(perms) => self.require_any(perms),
            AuthPolicy::SessionAll(perms) => {
                self.require_session()?;
                self.require_all(perms)
            }
            AuthPolicy::SessionAny(perms) => {
                self.require_session()?;
                self.require_any(perms)
            }
            AuthPolicy::SessionAdmin => self.require_admin_session(),
        }
    }
}

/// Authenticated actor + request audit metadata passed into core mutation services.
#[derive(Debug, Clone)]
pub struct ActorContext {
    pub principal: AuthPrincipal,
    pub audit: AuditContext,
}

impl ActorContext {
    pub fn new(principal: AuthPrincipal, audit: AuditContext) -> Self {
        Self { principal, audit }
    }

    pub fn user_id(&self) -> UserId {
        self.principal.user_id
    }

    pub fn require(&self, perm: Permission) -> Result<(), CoreError> {
        self.principal.require(perm)
    }

    pub fn require_session(&self) -> Result<(), CoreError> {
        self.principal.require_session()
    }

    pub fn enforce(&self, policy: AuthPolicy) -> Result<(), CoreError> {
        self.principal.enforce(policy)
    }
}

pub(crate) async fn load_principal_conn<C: ConnectionTrait>(
    conn: &C,
    user: &users::Model,
) -> Result<AuthPrincipal, CoreError> {
    let user_id: UserId = user.id.parse().map_err(|e| {
        CoreError::Internal(anyhow::anyhow!("invalid user UUID '{}': {e}", user.id))
    })?;

    let links = user_roles::Entity::find()
        .filter(user_roles::Column::UserId.eq(&user.id))
        .all(conn)
        .await?;

    let mut role_ids: Vec<i64> = links.into_iter().map(|l| l.role_id).collect();
    role_ids.sort_unstable();
    role_ids.dedup();

    let assigned_roles = if role_ids.is_empty() {
        Vec::new()
    } else {
        roles::Entity::find()
            .filter(roles::Column::Id.is_in(role_ids.clone()))
            .order_by_asc(roles::Column::Name)
            .all(conn)
            .await?
    };

    let role_perms = if role_ids.is_empty() {
        Vec::new()
    } else {
        role_permissions::Entity::find()
            .filter(role_permissions::Column::RoleId.is_in(role_ids))
            .all(conn)
            .await?
    };

    let mut perms_by_role: HashMap<i64, Vec<String>> = HashMap::new();
    for rp in role_perms {
        perms_by_role
            .entry(rp.role_id)
            .or_default()
            .push(rp.permission);
    }

    let role_names: Vec<String> = assigned_roles.iter().map(|r| r.name.clone()).collect();
    let role_policies: Vec<RolePolicy> = assigned_roles
        .into_iter()
        .map(|role| {
            let perms = perms_by_role.remove(&role.id).unwrap_or_default();
            RolePolicy {
                name: role.name,
                is_system: role.is_system,
                permissions: perms,
            }
        })
        .collect();

    let override_rows = user_permission_overrides::Entity::find()
        .filter(user_permission_overrides::Column::UserId.eq(&user.id))
        .order_by_asc(user_permission_overrides::Column::Permission)
        .all(conn)
        .await?;
    let mut overrides = Vec::with_capacity(override_rows.len());
    for ov in override_rows {
        if let Ok(effect) = ov.effect.parse::<PermissionEffect>() {
            overrides.push(PermissionOverride {
                permission: ov.permission,
                effect,
            });
        }
    }

    let permissions = compute_effective_permissions(&role_policies, &overrides);

    Ok(AuthPrincipal {
        user_id,
        username: user.username.clone(),
        email: user.email.clone(),
        roles: role_names,
        permissions,
        auth_method: AuthMethod::Session,
        api_key_id: None,
        session_token_hash: None,
        session_provider: None,
        session_subject: None,
        credential_expires_at: None,
        auth_epoch: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use marquee_domain::permissions::{ALL_PERMISSIONS, ROLE_VIEWER};

    #[test]
    fn auth_principal_enforces_typed_policies() {
        let uid = UserId::new_v7();
        let mut perms = BTreeSet::new();
        perms.insert(Permission::LibraryView.as_str().to_string());
        let session_viewer = AuthPrincipal {
            user_id: uid,
            username: "viewer".to_string(),
            email: None,
            roles: vec![ROLE_VIEWER.to_string()],
            permissions: perms,
            auth_method: AuthMethod::Session,
            api_key_id: None,
            session_token_hash: Some("hash".to_string()),
            session_provider: Some("local".to_string()),
            session_subject: None,
            credential_expires_at: None,
            auth_epoch: 0,
        };
        assert!(session_viewer.has(Permission::LibraryView));
        assert!(
            session_viewer
                .enforce(AuthPolicy::RequireAll(&[Permission::LibraryView]))
                .is_ok()
        );
        assert!(
            session_viewer
                .enforce(AuthPolicy::SessionAll(&[Permission::LibraryView]))
                .is_ok()
        );
        assert!(session_viewer.enforce(AuthPolicy::SessionAdmin).is_err());

        let api_admin = AuthPrincipal {
            user_id: uid,
            username: "admin".to_string(),
            email: None,
            roles: vec![ROLE_ADMIN.to_string()],
            permissions: ALL_PERMISSIONS.iter().map(|s| (*s).to_string()).collect(),
            auth_method: AuthMethod::ApiKey { scoped: false },
            api_key_id: Some(ApiKeyId::new(1)),
            session_token_hash: None,
            session_provider: None,
            session_subject: None,
            credential_expires_at: None,
            auth_epoch: 0,
        };
        assert!(api_admin.enforce(AuthPolicy::SelfServiceSession).is_err());
        assert!(api_admin.enforce(AuthPolicy::SessionAdmin).is_err());
        assert!(
            api_admin
                .enforce(AuthPolicy::SessionAll(&[Permission::SystemUsers]))
                .is_err()
        );
        assert!(
            api_admin
                .enforce(AuthPolicy::RequireAll(&[Permission::SystemUsers]))
                .is_ok()
        );
    }
}
