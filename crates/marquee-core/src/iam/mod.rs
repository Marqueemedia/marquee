mod roles;
mod sessions_audit;
pub(crate) mod users;

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use marquee_db::DbPools;
use marquee_domain::{
    AuditLogId, PermissionEffect, RoleId, SessionId, UserId, UserIdentityId,
};

use crate::auth::AuthService;

pub use self::sessions_audit::{AuditLogPruningJobHandler, SessionCleanupJobHandler};

pub const JOB_SESSION_CLEANUP: &str = "session_cleanup";
pub const JOB_AUDIT_LOG_PRUNING: &str = "audit_log_pruning";
pub const MAX_PREFERENCES_JSON_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserIdentityView {
    pub id: UserIdentityId,
    pub provider: String,
    pub provider_subject: String,
    pub created_at: DateTime<Utc>,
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
    pub permissions: BTreeSet<String>,
    pub overrides: Vec<PermissionOverrideInput>,
    pub identities: Vec<UserIdentityView>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateUserInput {
    pub username: String,
    pub email: Option<String>,
    pub password: Option<String>,
    #[serde(default)]
    pub role_ids: Vec<RoleId>,
    #[serde(default)]
    pub disabled: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateUserInput {
    pub username: Option<String>,
    pub email: Option<Option<String>>,
    pub password: Option<String>,
    pub role_ids: Option<Vec<RoleId>>,
    pub disabled: Option<bool>,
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
    pub expires_at: DateTime<Utc>,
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
}

impl IamService {
    pub fn new(db: DbPools, auth: AuthService) -> Self {
        Self { db, auth }
    }
}
