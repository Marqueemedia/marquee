//! Core Identity & Access Management (users, roles, overrides, sessions, identity revocation, audit).
//!
//! Owns CRUD for `users`, `roles`, `role_permissions`, `user_roles`, `user_permission_overrides`,
//! admin session/identity revocation, and audit log querying.
//! Does *not* own external IdP protocol handshakes (`external_auth/`), password/API-key auth
//! (`auth/`), or sidecar tables (`invites/`, `requests/`, `watchlist/`).
//! Invariants: delegates sidecar role-delete, user-privilege, and identity-unlink hooks through
//! `RoleDeleteGuard`, `UserPrivilegeGuard`, and `IdentityLifecycleHook` traits; redacts passwords
//! in `Debug`; filters non-login provider tokens out of `UserView.identities`.

pub(crate) mod anti_escalation;
mod audit_jobs;
pub(crate) mod contracts;
mod roles;
mod roles_auth_refs;
mod sessions_audit;
mod user_overrides;
mod user_views;
pub(crate) mod users;

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use marquee_db::DbPools;
use marquee_domain::{
    AuditLogId, PermissionEffect, RoleId, SessionId, UserId, UserIdentityId,
};

use crate::auth::AuthService;
use crate::config_store::ConfigStore;
use crate::hooks::{IamLifecycleHook, IdentityLifecycleHook, RoleDeleteGuard, UserPrivilegeGuard};

pub(crate) use self::anti_escalation::{
    ensure_perms_subset, load_roles_effective_permissions_conn, resolve_actor_context_tx,
};
pub(crate) use self::contracts::{
    ManageRoleOptions, ManageUserOptions, ProvisionUserSpec, RoleRbacSummary, UserRbacSummary,
};
pub use self::audit_jobs::{AuditLogPruningJobHandler, SessionCleanupJobHandler};

pub const JOB_SESSION_CLEANUP: &str = "session_cleanup";
pub const JOB_AUDIT_LOG_PRUNING: &str = "audit_log_pruning";
pub const MAX_PREFERENCES_JSON_BYTES: usize = 64 * 1024;

fn default_client_kind() -> String {
    "web".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserIdentityView {
    pub id: UserIdentityId,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_issuer: Option<String>,
    pub provider_subject: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserRoleAssignmentView {
    pub role_id: RoleId,
    pub role_name: String,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionOverrideInput {
    pub permission: String,
    pub effect: PermissionEffect,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserView {
    pub id: UserId,
    pub username: String,
    pub email: Option<String>,
    pub disabled: bool,
    pub has_local_password: bool,
    pub roles: Vec<String>,
    #[serde(default)]
    pub role_assignments: Vec<UserRoleAssignmentView>,
    pub permissions: BTreeSet<String>,
    pub overrides: Vec<PermissionOverrideInput>,
    pub identities: Vec<UserIdentityView>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone)]
pub struct CreateUserInput {
    pub username: String,
    pub email: Option<String>,
    pub password: Option<SecretString>,
    pub role_ids: Vec<RoleId>,
    pub disabled: bool,
}

impl fmt::Debug for CreateUserInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateUserInput")
            .field("username", &self.username)
            .field("email", &self.email)
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .field("role_ids", &self.role_ids)
            .field("disabled", &self.disabled)
            .finish()
    }
}

#[derive(Clone)]
pub struct UpdateUserInput {
    pub username: Option<String>,
    pub email: Option<Option<String>>,
    pub password: Option<SecretString>,
    pub role_ids: Option<Vec<RoleId>>,
    pub disabled: Option<bool>,
}

impl fmt::Debug for UpdateUserInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateUserInput")
            .field("username", &self.username)
            .field("email", &self.email)
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .field("role_ids", &self.role_ids)
            .field("disabled", &self.disabled)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoleView {
    pub id: RoleId,
    pub name: String,
    pub description: Option<String>,
    pub is_system: bool,
    pub permissions: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SaveRoleInput {
    pub name: String,
    pub description: Option<String>,
    #[serde(default)]
    pub permissions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionView {
    pub id: SessionId,
    pub user_id: UserId,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    #[serde(default)]
    pub auth_provider: Option<String>,
    #[serde(default = "default_client_kind")]
    pub client_kind: String,
    #[serde(default)]
    pub device_name: Option<String>,
    #[serde(default)]
    pub device_model: Option<String>,
    #[serde(default)]
    pub app_version: Option<String>,
    #[serde(default)]
    pub last_seen_at: Option<DateTime<Utc>>,
    pub expires_at: DateTime<Utc>,
    #[serde(default)]
    pub refresh_expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct AuditLogFilter {
    pub user_id: Option<UserId>,
    pub event_type: Option<String>,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditLogView {
    pub id: AuditLogId,
    pub user_id: Option<String>,
    pub event_type: String,
    pub provider: Option<String>,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    pub details: Option<Value>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditLogPageResponse {
    pub items: Vec<AuditLogView>,
    pub total: u64,
    pub page: u64,
    pub page_size: u64,
    pub has_more: bool,
}

#[derive(Clone)]
pub struct IamService {
    db: DbPools,
    auth: AuthService,
    config_store: Option<ConfigStore>,
    role_delete_guards: Vec<Arc<dyn RoleDeleteGuard>>,
    user_privilege_guards: Vec<Arc<dyn UserPrivilegeGuard>>,
    identity_hooks: Vec<Arc<dyn IdentityLifecycleHook>>,
    iam_lifecycle_hooks: Vec<Arc<dyn IamLifecycleHook>>,
}

impl IamService {
    pub fn new(db: DbPools, auth: AuthService) -> Self {
        Self {
            db,
            auth,
            config_store: None,
            role_delete_guards: Vec::new(),
            user_privilege_guards: Vec::new(),
            identity_hooks: Vec::new(),
            iam_lifecycle_hooks: Vec::new(),
        }
    }

    pub fn with_config_store(mut self, config_store: ConfigStore) -> Self {
        self.config_store = Some(config_store);
        self
    }

    pub fn with_role_delete_guard(mut self, guard: Arc<dyn RoleDeleteGuard>) -> Self {
        self.role_delete_guards.push(guard);
        self
    }

    pub fn with_user_privilege_guard(mut self, guard: Arc<dyn UserPrivilegeGuard>) -> Self {
        self.user_privilege_guards.push(guard);
        self
    }

    pub fn with_identity_hook(mut self, hook: Arc<dyn IdentityLifecycleHook>) -> Self {
        self.identity_hooks.push(hook);
        self
    }

    pub fn with_iam_lifecycle_hook(mut self, hook: Arc<dyn IamLifecycleHook>) -> Self {
        self.iam_lifecycle_hooks.push(hook);
        self
    }
}
