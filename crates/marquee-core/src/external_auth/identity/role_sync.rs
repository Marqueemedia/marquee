//! IdP group-to-role synchronization and stale provider-role cleanup.
//!
//! Owns `clear_stale_provider_roles_if_any`, `sync_provider_roles_if_changed`, and
//! `assign_roles_for_source_tx`.
//! Does *not* own identity lookup or auto-provisioning (`external_auth::identity`).
//! Invariants: follows canonical PG lock order (`roles(Admin)` -> `users(user_id)`); uses
//! `OnConflict::do_nothing` on `(user_id, role_id, source)` inserts; promotes last usable Admin
//! to `source = "manual"` and records `promoted_manual_admin_role_id` in audit logs.

use std::collections::{BTreeSet, HashSet};

use sea_orm::sea_query::OnConflict;
use sea_orm::{ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, Set};
use serde_json::json;

use marquee_db::entities::{roles, user_roles, users};
use marquee_domain::{UserId, permissions::ROLE_ADMIN};

use crate::auth::{AuditContext, ensure_not_last_admin_with_proxy, record_audit_tx};
use crate::error::CoreError;
use crate::iam::anti_escalation::{lock_admin_role_tx, lock_users_sorted_tx};

use super::super::ExternalAuthService;

impl ExternalAuthService {
    /// Cleans up stale `source == provider` role rows when an admin clears `group_role_map`
    /// (`sync_existing == false`). If clearing leaves the user with no remaining roles, seeds
    /// `fallback_role_names` as `manual`; never demotes the last usable active Admin (IAM-02).
    pub(super) async fn clear_stale_provider_roles_if_any(
        &self,
        user_id: UserId,
        provider: &str,
        fallback_role_names: &[String],
        audit: &AuditContext,
    ) -> Result<(), CoreError> {
        let uid_str = user_id.to_string();
        let conn = self.db.read().conn();
        let has_stale = user_roles::Entity::find()
            .filter(user_roles::Column::UserId.eq(&uid_str))
            .filter(user_roles::Column::Source.eq(provider))
            .one(conn)
            .await?
            .is_some();
        if !has_stale {
            return Ok(());
        }

        let provider_owned = provider.to_string();
        let fallback_owned = fallback_role_names.to_vec();
        let audit_owned = audit.clone();
        let env_proxy = self.auth.env_trusted_proxies_configured();
        let changed = self
            .db
            .write_tx_retry(|tx| {
                let uid_str = uid_str.clone();
                let provider = provider_owned.clone();
                let fallback = fallback_owned.clone();
                let audit = audit_owned.clone();
                Box::pin(async move {
                    // Canonical PG lock order: Admin role -> target user.
                    let admin_role = lock_admin_role_tx(tx).await?;
                    lock_users_sorted_tx(tx, &[user_id]).await?;

                    if let Some(u) = users::Entity::find_by_id(&uid_str).one(tx).await?
                        && u.disabled
                    {
                        return Ok::<bool, CoreError>(false);
                    }
                    let all_links = user_roles::Entity::find()
                        .filter(user_roles::Column::UserId.eq(&uid_str))
                        .all(tx)
                        .await?;
                    let provider_ids: BTreeSet<i64> = all_links
                        .iter()
                        .filter(|ur| ur.source == provider)
                        .map(|ur| ur.role_id)
                        .collect();
                    if provider_ids.is_empty() {
                        return Ok(false);
                    }
                    let other_ids: BTreeSet<i64> = all_links
                        .iter()
                        .filter(|ur| ur.source != provider)
                        .map(|ur| ur.role_id)
                        .collect();

                    let mut promoted_manual_admin_id: Option<i64> = None;
                    if let Some(ref ar) = admin_role
                        && provider_ids.contains(&ar.id)
                        && !other_ids.contains(&ar.id)
                    {
                        match ensure_not_last_admin_with_proxy(tx, user_id, env_proxy).await {
                            Ok(()) => {}
                            Err(CoreError::Conflict(_)) => {
                                promoted_manual_admin_id = Some(ar.id);
                            }
                            Err(e) => return Err(e),
                        }
                    }

                    let to_remove: Vec<i64> = provider_ids.iter().copied().collect();
                    if to_remove.is_empty() {
                        return Ok(false);
                    }
                    for rid in &to_remove {
                        user_roles::Entity::delete_many()
                            .filter(user_roles::Column::UserId.eq(&uid_str))
                            .filter(user_roles::Column::RoleId.eq(*rid))
                            .filter(user_roles::Column::Source.eq(&provider))
                            .exec(tx)
                            .await?;
                    }
                    // Promote a last-Admin preserved role to `source = "manual"` so future
                    // `verify_forward_auth_live_groups` checks never loop 401 on a stale provider row.
                    if let Some(admin_rid) = promoted_manual_admin_id {
                        insert_user_role_idempotent_tx(tx, &uid_str, admin_rid, "manual").await?;
                    }

                    // If user now has no roles at all, assign the configured default role manually.
                    let mut seeded_fallback = Vec::new();
                    if other_ids.is_empty()
                        && promoted_manual_admin_id.is_none()
                        && !fallback.is_empty()
                    {
                        seeded_fallback =
                            assign_roles_for_source_tx(tx, &uid_str, "manual", &fallback).await?;
                    }

                    record_audit_tx(
                        tx,
                        Some(&uid_str),
                        "auth.external_roles_synced",
                        Some(&provider),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "removed_role_ids": to_remove,
                            "added_role_ids": Vec::<i64>::new(),
                            "promoted_manual_admin_role_id": promoted_manual_admin_id,
                            "fallback_manual_roles": seeded_fallback,
                            "reason": "group_role_map_cleared",
                        })),
                    )
                    .await?;
                    Ok(true)
                })
            })
            .await?;

        if changed {
            self.auth.sessions().invalidate_user(user_id).await;
        }
        Ok(())
    }

    /// Syncs `user_roles` rows with `source == provider` to match `desired_role_names`,
    /// preserving any `local`/`manual` roles and refusing to demote the last active Admin.
    /// Avoids opening a write transaction when the current provider roles already match.
    pub(super) async fn sync_provider_roles_if_changed(
        &self,
        user_id: UserId,
        provider: &str,
        desired_role_names: &[String],
        audit: &AuditContext,
    ) -> Result<(), CoreError> {
        let uid_str = user_id.to_string();
        let conn = self.db.read().conn();

        let target_roles = if desired_role_names.is_empty() {
            Vec::new()
        } else {
            roles::Entity::find()
                .filter(roles::Column::Name.is_in(desired_role_names.to_vec()))
                .all(conn)
                .await?
        };
        let desired_ids: BTreeSet<i64> = target_roles.iter().map(|r| r.id).collect();
        if target_roles.len() < desired_role_names.len() {
            let found_names: HashSet<&str> = target_roles.iter().map(|r| r.name.as_str()).collect();
            let missing: Vec<&str> = desired_role_names
                .iter()
                .map(String::as_str)
                .filter(|n| !found_names.contains(n))
                .collect();
            tracing::warn!(
                provider,
                user_id = %uid_str,
                missing_roles = ?missing,
                "External auth group-to-role mapping referenced missing Marquee roles"
            );
        }

        let current_ids: BTreeSet<i64> = user_roles::Entity::find()
            .filter(user_roles::Column::UserId.eq(&uid_str))
            .filter(user_roles::Column::Source.eq(provider))
            .all(conn)
            .await?
            .into_iter()
            .map(|ur| ur.role_id)
            .collect();

        if current_ids == desired_ids {
            return Ok(());
        }

        let provider_owned = provider.to_string();
        let desired_names_owned = desired_role_names.to_vec();
        let audit_owned = audit.clone();
        let env_proxy = self.auth.env_trusted_proxies_configured();
        let changed = self
            .db
            .write_tx_retry(|tx| {
                let uid_str = uid_str.clone();
                let provider = provider_owned.clone();
                let desired_names = desired_names_owned.clone();
                let audit = audit_owned.clone();
                Box::pin(async move {
                    // Canonical PG lock order: Admin role -> target user.
                    let admin_role = lock_admin_role_tx(tx).await?;
                    lock_users_sorted_tx(tx, &[user_id]).await?;

                    if let Some(u) = users::Entity::find_by_id(&uid_str).one(tx).await?
                        && u.disabled
                    {
                        return Ok::<bool, CoreError>(false);
                    }

                    let target_roles = if desired_names.is_empty() {
                        Vec::new()
                    } else {
                        roles::Entity::find()
                            .filter(roles::Column::Name.is_in(desired_names))
                            .all(tx)
                            .await?
                    };
                    let desired_ids: BTreeSet<i64> = target_roles.iter().map(|r| r.id).collect();

                    let all_user_links = user_roles::Entity::find()
                        .filter(user_roles::Column::UserId.eq(&uid_str))
                        .all(tx)
                        .await?;
                    let current_provider_ids: BTreeSet<i64> = all_user_links
                        .iter()
                        .filter(|ur| ur.source == provider)
                        .map(|ur| ur.role_id)
                        .collect();

                    // Protect last active Admin from accidental demotion during provider role sync
                    // by promoting the preserved Admin role to `source = "manual"` so subsequent
                    // `verify_forward_auth_live_groups` checks match `desired_ids` without looping 401.
                    let mut promoted_manual_admin_id: Option<i64> = None;
                    let admin_role_id = match admin_role {
                        Some(ref ar) => Some(ar.id),
                        None => roles::Entity::find()
                            .filter(roles::Column::Name.eq(ROLE_ADMIN))
                            .filter(roles::Column::IsSystem.eq(true))
                            .one(tx)
                            .await?
                            .map(|r| r.id),
                    };
                    if let Some(arid) = admin_role_id
                        && current_provider_ids.contains(&arid)
                        && !desired_ids.contains(&arid)
                    {
                        let has_admin_from_other_source = all_user_links
                            .iter()
                            .any(|ur| ur.role_id == arid && ur.source != provider);
                        if !has_admin_from_other_source {
                            let is_last_admin = match ensure_not_last_admin_with_proxy(
                                tx,
                                user_id,
                                env_proxy,
                            )
                            .await
                            {
                                Ok(()) => false,
                                Err(CoreError::Conflict(_)) => true,
                                Err(e) => return Err(e),
                            };
                            if is_last_admin {
                                tracing::warn!(
                                    provider = %provider,
                                    user_id = %uid_str,
                                    "Promoting Admin role to manual during external auth role sync to prevent last-admin lockout"
                                );
                                promoted_manual_admin_id = Some(arid);
                            }
                        }
                    }

                    if current_provider_ids == desired_ids && promoted_manual_admin_id.is_none() {
                        return Ok::<bool, CoreError>(false);
                    }

                    let removed_ids: Vec<i64> = current_provider_ids
                        .difference(&desired_ids)
                        .copied()
                        .collect();
                    let added_ids: Vec<i64> = desired_ids
                        .difference(&current_provider_ids)
                        .copied()
                        .collect();

                    for removed_role_id in &removed_ids {
                        user_roles::Entity::delete_many()
                            .filter(user_roles::Column::UserId.eq(&uid_str))
                            .filter(user_roles::Column::RoleId.eq(*removed_role_id))
                            .filter(user_roles::Column::Source.eq(&provider))
                            .exec(tx)
                            .await?;
                    }
                    if let Some(admin_rid) = promoted_manual_admin_id {
                        insert_user_role_idempotent_tx(tx, &uid_str, admin_rid, "manual").await?;
                    }
                    for added_role_id in &added_ids {
                        insert_user_role_idempotent_tx(tx, &uid_str, *added_role_id, &provider)
                            .await?;
                    }

                    record_audit_tx(
                        tx,
                        Some(&uid_str),
                        "auth.external_roles_synced",
                        Some(&provider),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "removed_role_ids": removed_ids,
                            "added_role_ids": added_ids,
                            "promoted_manual_admin_role_id": promoted_manual_admin_id,
                        })),
                    )
                    .await?;
                    Ok(true)
                })
            })
            .await?;

        if changed {
            self.auth.sessions().invalidate_user(user_id).await;
        }
        Ok(())
    }
}

async fn insert_user_role_idempotent_tx(
    tx: &DatabaseTransaction,
    user_id: &str,
    role_id: i64,
    source: &str,
) -> Result<(), CoreError> {
    user_roles::Entity::insert(user_roles::ActiveModel {
        user_id: Set(user_id.to_string()),
        role_id: Set(role_id),
        source: Set(source.to_string()),
    })
    .on_conflict(
        OnConflict::columns([
            user_roles::Column::UserId,
            user_roles::Column::RoleId,
            user_roles::Column::Source,
        ])
        .do_nothing()
        .to_owned(),
    )
    .exec_without_returning(tx)
    .await?;
    Ok(())
}

pub(super) async fn assign_roles_for_source_tx(
    tx: &DatabaseTransaction,
    user_id: &str,
    source: &str,
    role_names: &[String],
) -> Result<Vec<String>, CoreError> {
    if role_names.is_empty() {
        return Ok(Vec::new());
    }
    let found_roles = roles::Entity::find()
        .filter(roles::Column::Name.is_in(role_names.to_vec()))
        .all(tx)
        .await?;

    if found_roles.len() < role_names.len() {
        let found_set: HashSet<&str> = found_roles.iter().map(|r| r.name.as_str()).collect();
        let missing: Vec<&str> = role_names
            .iter()
            .map(String::as_str)
            .filter(|n| !found_set.contains(n))
            .collect();
        tracing::warn!(
            provider = source,
            user_id,
            missing_roles = ?missing,
            "Auto-provisioning skipped unknown Marquee roles"
        );
    }

    let mut assigned_names = Vec::with_capacity(found_roles.len());
    for role in found_roles {
        insert_user_role_idempotent_tx(tx, user_id, role.id, source).await?;
        assigned_names.push(role.name);
    }
    assigned_names.sort();
    Ok(assigned_names)
}
