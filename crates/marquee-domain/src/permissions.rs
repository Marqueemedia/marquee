//! Canonical RBAC roles, typed permissions, authorization policies, and login-provider registry.
//!
//! Owns the closed [`Permission`] enum, [`AuthPolicy`] algebra, built-in role constants,
//! [`LOGIN_IDENTITY_PROVIDERS`], and pure [`compute_effective_permissions`] resolution.
//! Does *not* own database persistence, session caching, or HTTP extraction (`marquee-core` /
//! `marquee-server`).
//! Invariants: system `Admin` always expands to all 14 canonical permissions and cannot be
//! stripped by `Deny` overrides; non-login providers (e.g. `mdblist`) are never login identities.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{ParseEnumError, PermissionEffect};

pub const ROLE_ADMIN: &str = "Admin";
pub const ROLE_MODERATOR: &str = "Moderator";
pub const ROLE_USER: &str = "User";
pub const ROLE_REQUESTER: &str = "Requester";
pub const ROLE_VIEWER: &str = "Viewer";

/// Returns `true` for the five built-in roles seeded by Marquee (`Admin`,
/// `Moderator`, `User`, `Requester`, `Viewer`). Built-in roles cannot be deleted
/// because user creation and external-provider provisioning rely on them.
pub fn is_builtin_role(name: &str) -> bool {
    matches!(
        name,
        ROLE_ADMIN | ROLE_MODERATOR | ROLE_USER | ROLE_REQUESTER | ROLE_VIEWER
    )
}

/// Case-insensitive check for built-in role names (used when preventing custom
/// roles from colliding with seeded built-in role names).
pub fn is_builtin_role_case_insensitive(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.eq_ignore_ascii_case(ROLE_ADMIN)
        || trimmed.eq_ignore_ascii_case(ROLE_MODERATOR)
        || trimmed.eq_ignore_ascii_case(ROLE_USER)
        || trimmed.eq_ignore_ascii_case(ROLE_REQUESTER)
        || trimmed.eq_ignore_ascii_case(ROLE_VIEWER)
}

/// Canonical external providers permitted to authenticate a Marquee user login.
///
/// Non-login integration tokens (such as personal MDBList Watchlist keys) must NEVER be
/// included here or stored in `user_identities`, so lockout-protection checks count usable
/// authentication methods only.
pub const LOGIN_IDENTITY_PROVIDERS: &[&str] =
    &["oidc", "plex", "jellyfin", "forward_auth", "silo"];

/// Returns `true` when `provider` is a canonical external login identity provider.
pub fn is_login_identity_provider(provider: &str) -> bool {
    let normalized = provider.trim().to_ascii_lowercase();
    LOGIN_IDENTITY_PROVIDERS.contains(&normalized.as_str())
}

/// Strongly typed canonical RBAC permission enforced across `/api/v1/*`, `/api/v3/*`, SSE,
/// and `marquee-core` service mutations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema)]
pub enum Permission {
    #[serde(rename = "library.view")]
    LibraryView,
    #[serde(rename = "library.manage")]
    LibraryManage,
    #[serde(rename = "library.delete")]
    LibraryDelete,
    #[serde(rename = "calendar.view")]
    CalendarView,
    #[serde(rename = "queue.view")]
    QueueView,
    #[serde(rename = "queue.manage")]
    QueueManage,
    #[serde(rename = "requests.create")]
    RequestsCreate,
    #[serde(rename = "requests.auto_approve")]
    RequestsAutoApprove,
    #[serde(rename = "requests.unlimited")]
    RequestsUnlimited,
    #[serde(rename = "requests.manage")]
    RequestsManage,
    #[serde(rename = "lists.personal")]
    PersonalLists,
    #[serde(rename = "system.settings")]
    SystemSettings,
    #[serde(rename = "system.users")]
    SystemUsers,
    #[serde(rename = "system.audit")]
    SystemAudit,
}

impl Permission {
    /// All 14 canonical [`Permission`] variants in canonical order.
    pub const ALL: &'static [Permission] = &[
        Self::LibraryView,
        Self::LibraryManage,
        Self::LibraryDelete,
        Self::CalendarView,
        Self::QueueView,
        Self::QueueManage,
        Self::RequestsCreate,
        Self::RequestsAutoApprove,
        Self::RequestsUnlimited,
        Self::RequestsManage,
        Self::PersonalLists,
        Self::SystemSettings,
        Self::SystemUsers,
        Self::SystemAudit,
    ];

    /// Canonical wire/DB string representation (e.g. `"library.manage"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LibraryView => "library.view",
            Self::LibraryManage => "library.manage",
            Self::LibraryDelete => "library.delete",
            Self::CalendarView => "calendar.view",
            Self::QueueView => "queue.view",
            Self::QueueManage => "queue.manage",
            Self::RequestsCreate => "requests.create",
            Self::RequestsAutoApprove => "requests.auto_approve",
            Self::RequestsUnlimited => "requests.unlimited",
            Self::RequestsManage => "requests.manage",
            Self::PersonalLists => "lists.personal",
            Self::SystemSettings => "system.settings",
            Self::SystemUsers => "system.users",
            Self::SystemAudit => "system.audit",
        }
    }
}

impl fmt::Display for Permission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Permission {
    type Err = ParseEnumError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "library.view" => Ok(Self::LibraryView),
            "library.manage" => Ok(Self::LibraryManage),
            "library.delete" => Ok(Self::LibraryDelete),
            "calendar.view" => Ok(Self::CalendarView),
            "queue.view" => Ok(Self::QueueView),
            "queue.manage" => Ok(Self::QueueManage),
            "requests.create" => Ok(Self::RequestsCreate),
            "requests.auto_approve" => Ok(Self::RequestsAutoApprove),
            "requests.unlimited" => Ok(Self::RequestsUnlimited),
            "requests.manage" => Ok(Self::RequestsManage),
            "lists.personal" => Ok(Self::PersonalLists),
            "system.settings" => Ok(Self::SystemSettings),
            "system.users" => Ok(Self::SystemUsers),
            "system.audit" => Ok(Self::SystemAudit),
            other => Err(ParseEnumError {
                kind: "Permission",
                value: other.to_string(),
            }),
        }
    }
}

/// Declarative route/service authorization policy evaluated against an authenticated principal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthPolicy {
    /// Intentionally unauthenticated endpoint (health, login, OAuth/invite handshake).
    Public,
    /// Authenticated via session or API key; data strictly scoped to `principal.user_id`.
    SelfServiceRead,
    /// Requires interactive `AuthMethod::Session`; strictly scoped to `principal.user_id`.
    SelfServiceSession,
    /// Session or API key holding every listed permission.
    RequireAll(&'static [Permission]),
    /// Session or API key holding at least one listed permission.
    RequireAny(&'static [Permission]),
    /// Interactive `AuthMethod::Session` holding every listed permission (rejects API keys).
    SessionAll(&'static [Permission]),
    /// Interactive `AuthMethod::Session` holding at least one listed permission (rejects API keys).
    SessionAny(&'static [Permission]),
    /// Interactive `AuthMethod::Session` AND effective system `Admin` role (rejects API keys).
    SessionAdmin,
}

/// All 14 canonical permissions actively enforced across Marquee's API and scoped API keys.
pub const ALL_PERMISSIONS: &[&str] = &[
    // Library & Calendar
    "library.view",
    "library.manage",
    "library.delete",
    "calendar.view",
    // Downloads & Queue
    "queue.view",
    "queue.manage",
    // Requests & Personal Lists
    "requests.create",
    "requests.auto_approve",
    "requests.unlimited",
    "requests.manage",
    "lists.personal",
    // System & Security
    "system.settings",
    "system.users",
    "system.audit",
];

/// Returns `true` when `perm` is one of the canonical permissions in [`ALL_PERMISSIONS`].
pub fn is_valid_permission(perm: &str) -> bool {
    ALL_PERMISSIONS.contains(&perm)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RolePolicy {
    pub name: String,
    pub is_system: bool,
    pub permissions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PermissionOverride {
    pub permission: String,
    pub effect: PermissionEffect,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UserPolicyOverrides {
    #[serde(default)]
    pub grant_permissions: Vec<String>,
    #[serde(default)]
    pub deny_permissions: Vec<String>,
}

impl UserPolicyOverrides {
    pub fn to_overrides(&self) -> Vec<PermissionOverride> {
        let mut out =
            Vec::with_capacity(self.grant_permissions.len() + self.deny_permissions.len());
        for permission in &self.grant_permissions {
            out.push(PermissionOverride {
                permission: permission.clone(),
                effect: PermissionEffect::Grant,
            });
        }
        for permission in &self.deny_permissions {
            out.push(PermissionOverride {
                permission: permission.clone(),
                effect: PermissionEffect::Deny,
            });
        }
        out
    }
}

/// Expands a single role's permissions into a canonical set of permission
/// strings (expanding `"*"` and system `Admin` to [`ALL_PERMISSIONS`]).
pub fn expand_role_permissions(role: &RolePolicy) -> BTreeSet<String> {
    let mut perms = BTreeSet::new();
    if role.is_system && role.name == ROLE_ADMIN {
        for p in ALL_PERMISSIONS {
            perms.insert((*p).to_string());
        }
        return perms;
    }

    for entry in &role.permissions {
        let trimmed = entry.trim();
        if trimmed == "*" {
            for p in ALL_PERMISSIONS {
                perms.insert((*p).to_string());
            }
        } else if is_valid_permission(trimmed) {
            perms.insert(trimmed.to_string());
        }
    }
    perms
}

/// Computes the union of permissions across all assigned roles, then applies
/// explicit per-user overrides. System `Admin` role always retains all permissions.
pub fn compute_effective_permissions(
    assigned_roles: &[RolePolicy],
    overrides: &[PermissionOverride],
) -> BTreeSet<String> {
    let mut perms = BTreeSet::new();
    let mut is_system_admin = false;

    for role in assigned_roles {
        if role.is_system && role.name == ROLE_ADMIN {
            is_system_admin = true;
        }
        perms.extend(expand_role_permissions(role));
    }

    for ov in overrides {
        if ov.effect == PermissionEffect::Grant {
            let trimmed = ov.permission.trim();
            if trimmed == "*" {
                for p in ALL_PERMISSIONS {
                    perms.insert((*p).to_string());
                }
            } else if is_valid_permission(trimmed) {
                perms.insert(trimmed.to_string());
            }
        }
    }
    // Admin system permissions cannot be stripped via overrides.
    if !is_system_admin {
        for ov in overrides {
            if ov.effect == PermissionEffect::Deny {
                let trimmed = ov.permission.trim();
                if trimmed == "*" {
                    perms.clear();
                } else {
                    perms.remove(trimmed);
                }
            }
        }
    }

    perms
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_roles_and_valid_permissions() {
        assert!(is_builtin_role(ROLE_ADMIN));
        assert!(is_builtin_role(ROLE_MODERATOR));
        assert!(is_builtin_role(ROLE_USER));
        assert!(is_builtin_role(ROLE_REQUESTER));
        assert!(is_builtin_role(ROLE_VIEWER));
        assert!(!is_builtin_role("CustomRole"));
        assert!(is_builtin_role_case_insensitive("admin"));
        assert!(is_builtin_role_case_insensitive("requester"));
        assert!(is_builtin_role_case_insensitive("  VIEWER "));
        assert!(!is_builtin_role_case_insensitive("CustomRole"));

        assert_eq!(ALL_PERMISSIONS.len(), 14);
        assert_eq!(Permission::ALL.len(), ALL_PERMISSIONS.len());
        for (perm, raw) in Permission::ALL.iter().zip(ALL_PERMISSIONS.iter()) {
            assert_eq!(perm.as_str(), *raw);
            assert_eq!(perm.to_string(), *raw);
            assert_eq!(Permission::from_str(raw).unwrap(), *perm);
        }
        assert!(Permission::from_str("*").is_err());
        assert!(Permission::from_str("library.admin").is_err());
        assert!(is_login_identity_provider("plex"));
        assert!(is_login_identity_provider("OIDC"));
        assert!(is_login_identity_provider("jellyfin"));
        assert!(is_login_identity_provider("forward_auth"));
        assert!(is_login_identity_provider("silo"));
        assert!(!is_login_identity_provider("mdblist"));
        assert!(!is_login_identity_provider(""));
        assert!(is_valid_permission("library.view"));
        assert!(is_valid_permission("requests.create"));
        assert!(is_valid_permission("requests.manage"));
        assert!(is_valid_permission("system.audit"));
        assert!(!is_valid_permission("library.admin"));
    }

    #[test]
    fn expands_wildcard_and_system_admin() {
        let admin = RolePolicy {
            name: ROLE_ADMIN.to_string(),
            is_system: true,
            permissions: vec![],
        };
        let admin_perms = expand_role_permissions(&admin);
        assert_eq!(admin_perms.len(), ALL_PERMISSIONS.len());

        let wildcard = RolePolicy {
            name: "SuperUser".to_string(),
            is_system: false,
            permissions: vec!["*".to_string()],
        };
        assert_eq!(expand_role_permissions(&wildcard), admin_perms);
    }

    #[test]
    fn grant_and_deny_overrides_and_admin_immunity() {
        let viewer = RolePolicy {
            name: ROLE_VIEWER.to_string(),
            is_system: true,
            permissions: vec!["library.view".to_string(), "calendar.view".to_string()],
        };
        let overrides = vec![
            PermissionOverride {
                permission: "queue.view".to_string(),
                effect: PermissionEffect::Grant,
            },
            PermissionOverride {
                permission: "calendar.view".to_string(),
                effect: PermissionEffect::Deny,
            },
        ];

        let effective = compute_effective_permissions(std::slice::from_ref(&viewer), &overrides);
        assert!(effective.contains("library.view"));
        assert!(effective.contains("queue.view"));
        assert!(!effective.contains("calendar.view"));

        // System Admin cannot be stripped by deny overrides.
        let admin = RolePolicy {
            name: ROLE_ADMIN.to_string(),
            is_system: true,
            permissions: vec![],
        };
        let admin_effective = compute_effective_permissions(
            &[viewer.clone(), admin],
            &[PermissionOverride {
                permission: "system.users".to_string(),
                effect: PermissionEffect::Deny,
            }],
        );
        assert!(admin_effective.contains("system.users"));
        assert_eq!(admin_effective.len(), ALL_PERMISSIONS.len());

        // Wildcard overrides and invalid permission filtering
        let user_overrides = UserPolicyOverrides {
            grant_permissions: vec!["*".to_string(), "invalid.perm".to_string()],
            deny_permissions: vec!["system.settings".to_string()],
        };
        let eff = compute_effective_permissions(&[viewer], &user_overrides.to_overrides());
        assert_eq!(eff.len(), ALL_PERMISSIONS.len() - 1);
        assert!(!eff.contains("invalid.perm"));
        assert!(!eff.contains("system.settings"));

        let deny_all = compute_effective_permissions(
            &[RolePolicy {
                name: "All".to_string(),
                is_system: false,
                permissions: vec!["*".to_string()],
            }],
            &[PermissionOverride {
                permission: "*".to_string(),
                effect: PermissionEffect::Deny,
            }],
        );
        assert!(deny_all.is_empty());
    }
}
