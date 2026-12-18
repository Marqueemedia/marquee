use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::PermissionEffect;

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

/// All 13 canonical permissions actively enforced across Marquee's API and scoped API keys.
pub const ALL_PERMISSIONS: &[&str] = &[
    // Library & Calendar
    "library.view",
    "library.manage",
    "library.delete",
    "calendar.view",
    // Downloads & Queue
    "queue.view",
    "queue.manage",
    // Requests
    "requests.create",
    "requests.auto_approve",
    "requests.unlimited",
    "requests.manage",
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

        assert_eq!(ALL_PERMISSIONS.len(), 13);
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
