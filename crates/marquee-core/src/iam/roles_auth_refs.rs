//! Auth-settings role-reference helpers for Core IAM role rename/delete/guard checks.
//!
//! Owns case-insensitive Unicode-safe detection (`auth_settings_references_role`,
//! `auth_settings_references_any_tx`) and transactional rewriting
//! (`rewrite_auth_settings_role_name_tx`) of `settings.auth` `default_role` and `group_role_map`
//! entries. Does *not* own role CRUD (`iam::roles`) or external IdP config validation
//! (`settings::auth`).
//! Invariants: runs inside the caller's `DatabaseTransaction` while `settings(auth)` is already
//! locked; preserves provider structure verbatim when no role reference matches.

use chrono::{DateTime, FixedOffset};
use sea_orm::{ActiveModelTrait, DatabaseTransaction, EntityTrait, Set};
use serde_json::Value;

use marquee_db::entities::settings;

use crate::error::CoreError;
use crate::settings::CONFIG_KEY_AUTH;

/// Checks whether `settings.auth` references `role_name` in any provider `default_role` or
/// `group_role_map` value using Unicode-safe case-insensitive matching (IAM-03).
pub(super) fn auth_settings_references_role(val: &Value, role_name: &str) -> bool {
    let target_lower = role_name.to_lowercase();
    for ptr in [
        "/oidc/default_role",
        "/plex/default_role",
        "/jellyfin/default_role",
        "/forward_auth/default_role",
    ] {
        if val
            .pointer(ptr)
            .and_then(Value::as_str)
            .is_some_and(|r| r.to_lowercase() == target_lower)
        {
            return true;
        }
    }
    for ptr in ["/oidc/group_role_map", "/forward_auth/group_role_map"] {
        if let Some(map) = val.pointer(ptr).and_then(Value::as_object)
            && map
                .values()
                .filter_map(Value::as_str)
                .any(|r| r.to_lowercase() == target_lower)
        {
            return true;
        }
    }
    false
}

/// Checks whether `settings.auth` references any role name in `role_names`.
pub(super) async fn auth_settings_references_any_tx(
    tx: &DatabaseTransaction,
    role_names: &[&str],
) -> Result<bool, CoreError> {
    let Some(auth_row) = settings::Entity::find_by_id(CONFIG_KEY_AUTH)
        .one(tx)
        .await?
    else {
        return Ok(false);
    };
    let Ok(val) = serde_json::from_str::<Value>(&auth_row.value_text) else {
        return Ok(false);
    };
    Ok(role_names
        .iter()
        .any(|n| auth_settings_references_role(&val, n)))
}

/// Atomically rewrites any `settings.auth` role references from `old_name` to `new_name` inside
/// the role rename transaction, returning `true` if `settings.auth` was modified (IAM-03).
pub(super) async fn rewrite_auth_settings_role_name_tx(
    tx: &DatabaseTransaction,
    old_name: &str,
    new_name: &str,
    now: DateTime<FixedOffset>,
) -> Result<bool, CoreError> {
    let Some(row) = settings::Entity::find_by_id(CONFIG_KEY_AUTH)
        .one(tx)
        .await?
    else {
        return Ok(false);
    };
    let Ok(mut val) = serde_json::from_str::<Value>(&row.value_text) else {
        return Ok(false);
    };
    let old_lower = old_name.to_lowercase();
    let mut changed = false;
    for section in ["oidc", "plex", "jellyfin", "forward_auth"] {
        if let Some(obj) = val.get_mut(section).and_then(Value::as_object_mut) {
            if let Some(Value::String(dr)) = obj.get_mut("default_role")
                && dr.to_lowercase() == old_lower
            {
                *dr = new_name.to_string();
                changed = true;
            }
            if let Some(Value::Object(map)) = obj.get_mut("group_role_map") {
                for mapped in map.values_mut() {
                    if let Value::String(r) = mapped
                        && r.to_lowercase() == old_lower
                    {
                        *r = new_name.to_string();
                        changed = true;
                    }
                }
            }
        }
    }
    if changed {
        let encoded = serde_json::to_string(&val).map_err(|e| CoreError::Internal(e.into()))?;
        let mut am: settings::ActiveModel = row.into();
        am.value_text = Set(encoded);
        am.updated_at = Set(now);
        am.update(tx).await?;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn auth_settings_references_role_detects_default_and_group_map() {
        let val = json!({
            "oidc": {
                "default_role": "CustomOps",
                "group_role_map": { "devs": "Engineer" }
            }
        });
        assert!(auth_settings_references_role(&val, "customops"));
        assert!(auth_settings_references_role(&val, "Engineer"));
        assert!(!auth_settings_references_role(&val, "Viewer"));
    }
}
