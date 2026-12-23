//! Federated identity resolution, auto-provisioning, and IdP group-to-role synchronization.
//!
//! Owns `resolve_or_provision_identity`, `sync_provider_roles_if_changed`, case-insensitive
//! unique username allocation, and group claim mapping.
//! Does *not* own provider HTTP handshakes (`oidc.rs`, `plex.rs`, `jellyfin.rs`, `forward_auth.rs`).
//! Invariants: scopes identities by `(provider, provider_issuer, provider_subject)`; verifies
//! `!user.disabled` before syncing roles or mutating user state; cleans up stale `source = provider`
//! roles when `group_role_map` is cleared while protecting the last active usable Admin; writes
//! `auth.external_roles_synced` audit rows on every role change.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, Set,
    sea_query::{Expr, ExprTrait, Func},
};
use serde_json::{Value, json};
use uuid::Uuid;

use marquee_db::entities::{roles, user_identities, user_roles, users};
use marquee_domain::{UserId, permissions::ROLE_ADMIN};

use crate::auth::{
    AuditContext, ensure_not_last_admin, normalize_and_validate_email as auth_validate_email,
    record_audit_tx,
};
use crate::error::{CoreError, is_unique_violation};

use super::{ExternalAuthService, MAX_SUBJECT_LEN, non_empty_trimmed, normalize_provider_issuer};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ResolvedRoles {
    pub role_names: Vec<String>,
    pub sync_existing: bool,
}

impl ResolvedRoles {
    pub fn default_only(default_role: &str) -> Self {
        let role = default_role.trim();
        let role_names = if role.is_empty() {
            Vec::new()
        } else {
            vec![role.to_string()]
        };
        Self {
            role_names,
            sync_existing: false,
        }
    }
}

pub(super) struct IdentityResolutionInput<'a> {
    pub provider: &'a str,
    pub provider_issuer: &'a str,
    pub subject: &'a str,
    pub username_hint: &'a str,
    pub email: Option<&'a str>,
    pub auto_provision: bool,
    pub roles: ResolvedRoles,
    pub audit: &'a AuditContext,
}

/// Extract group names from an OIDC claim map (array of strings or comma-separated string).
pub(super) fn extract_claim_groups(
    extra: &serde_json::Map<String, Value>,
    claim_name: &str,
) -> Vec<String> {
    let key = claim_name.trim();
    if key.is_empty() {
        return Vec::new();
    }
    match extra.get(key) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        Some(Value::String(raw)) => raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// Resolve all Marquee roles mapped from an external provider's groups.
///
/// - When `group_role_map` is empty, returns `[default_role]` with `sync_existing = false`
///   so manually managed Marquee roles are untouched on subsequent logins (and any legacy
///   stale `source == provider` rows from an earlier mapping are cleaned up safely).
/// - When `group_role_map` is non-empty, collects **all** matching roles (exact match first
///   per group, else case-insensitive match), deduplicated in deterministic order, falling back
///   to `[default_role]` when no groups match, with `sync_existing = true` so provider-sourced
///   (`source = provider`) roles stay in sync across logins without touching `local`/`manual` roles.
pub(super) fn resolve_mapped_roles(
    groups: &[String],
    group_role_map: &BTreeMap<String, String>,
    default_role: &str,
) -> ResolvedRoles {
    if group_role_map.is_empty() {
        return ResolvedRoles::default_only(default_role);
    }

    let mut matched = BTreeSet::new();
    for raw_group in groups {
        let g = raw_group.trim();
        if g.is_empty() {
            continue;
        }
        if let Some(role) = group_role_map.get(g)
            && !role.trim().is_empty()
        {
            matched.insert(role.trim().to_string());
            continue;
        }
        for (k, role) in group_role_map {
            if k.eq_ignore_ascii_case(g) && !role.trim().is_empty() {
                matched.insert(role.trim().to_string());
            }
        }
    }

    let role_names = if matched.is_empty() {
        let fallback = default_role.trim();
        if fallback.is_empty() {
            Vec::new()
        } else {
            vec![fallback.to_string()]
        }
    } else {
        matched.into_iter().collect()
    };

    ResolvedRoles {
        role_names,
        sync_existing: true,
    }
}

pub(super) fn validate_subject(raw: &str, field: &'static str) -> Result<String, CoreError> {
    if raw.chars().any(char::is_control) {
        return Err(CoreError::validation(
            format!("{field} must not contain control characters"),
            Some(field),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::validation(
            format!("{field} is required"),
            Some(field),
        ));
    }
    if trimmed.len() > MAX_SUBJECT_LEN {
        return Err(CoreError::validation(
            format!("{field} must not exceed {MAX_SUBJECT_LEN} characters"),
            Some(field),
        ));
    }
    Ok(trimmed.to_string())
}

pub(super) fn normalize_and_validate_email(
    raw: Option<&str>,
    field: &'static str,
) -> Result<Option<String>, CoreError> {
    auth_validate_email(raw, field)
}

pub(super) fn sanitize_username_base(hint: &str, provider: &str) -> String {
    let cleaned: String = hint
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>();
    let base: String = cleaned.trim().chars().take(56).collect();
    if base.is_empty() {
        format!("{provider}_user")
    } else {
        base
    }
}

/// Allocate a case-insensitively unique username inside an active write transaction using a
/// single `LOWER(username) IN (...)` query (IAM-04).
pub(crate) async fn allocate_unique_username(
    tx: &DatabaseTransaction,
    hint: &str,
    provider: &str,
) -> Result<String, CoreError> {
    let base = sanitize_username_base(hint, provider);
    let mut candidates = Vec::with_capacity(21);
    candidates.push(base.clone());
    for suffix in 1..=20 {
        candidates.push(format!("{base}_{suffix}"));
    }
    let lower_candidates: Vec<String> = candidates.iter().map(|c| c.to_lowercase()).collect();

    let existing_lower: HashSet<String> = if base.is_ascii() {
        users::Entity::find()
            .filter(
                Expr::expr(Func::lower(Expr::col(users::Column::Username)))
                    .is_in(lower_candidates),
            )
            .all(tx)
            .await?
            .into_iter()
            .map(|u| u.username.to_lowercase())
            .collect()
    } else {
        // SQLite `LOWER()` folds only ASCII A-Z; fold all existing usernames in Rust for
        // non-ASCII hints so Unicode case collisions never occur on SQLite.
        users::Entity::find()
            .all(tx)
            .await?
            .into_iter()
            .map(|u| u.username.to_lowercase())
            .collect()
    };

    if let Some(free) = candidates
        .into_iter()
        .find(|c| !existing_lower.contains(&c.to_lowercase()))
    {
        return Ok(free);
    }

    let short = &Uuid::new_v4().simple().to_string()[..8];
    Ok(format!("{base}_{short}"))
}

pub(crate) fn build_identity_metadata_json(
    username: &str,
    email: Option<&str>,
) -> Option<String> {
    let uname = non_empty_trimmed(Some(username));
    let em = non_empty_trimmed(email);
    if uname.is_none() && em.is_none() {
        return None;
    }
    serde_json::to_string(&json!({
        "username": uname.unwrap_or(""),
        "email": em,
    }))
    .ok()
}

impl ExternalAuthService {
    /// Resolve an existing linked identity on the read pool (zero write-lock overhead on the
    /// hot path), reject disabled users before touching roles, sync provider-managed roles if
    /// `group_role_map` is configured (or clean up stale provider roles if cleared), or
    /// auto-provision a new user + identity inside a single write transaction.
    pub(super) async fn resolve_or_provision_identity(
        &self,
        input: IdentityResolutionInput<'_>,
    ) -> Result<UserId, CoreError> {
        let subject = validate_subject(input.subject, "subject").map_err(|_| {
            CoreError::Unauthorized("External identity provider returned an invalid subject".into())
        })?;
        let issuer = normalize_provider_issuer(input.provider_issuer);
        // External providers (e.g. Tailscale `@github` logins or internal IdP addresses) may send
        // non-RFC email strings; degrade unparseable external emails to `None` rather than blocking
        // authentication for linked or auto-provisioned users.
        let email = normalize_and_validate_email(input.email, "email")
            .ok()
            .flatten();

        // Fast-path read lookup so returning logins do not acquire SQLite's write lock.
        if let Some(existing_ident) = user_identities::Entity::find()
            .filter(user_identities::Column::Provider.eq(input.provider))
            .filter(user_identities::Column::ProviderIssuer.eq(&issuer))
            .filter(user_identities::Column::ProviderSubject.eq(&subject))
            .one(self.db.read().conn())
            .await?
        {
            let uid: UserId = existing_ident.user_id.parse().map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("Invalid user UUID: {e}"))
            })?;
            // Verify user is active BEFORE syncing provider roles or persisting tokens (MED-2).
            let Some(user) = users::Entity::find_by_id(&existing_ident.user_id)
                .one(self.db.read().conn())
                .await?
            else {
                return Err(CoreError::Unauthorized("Linked user not found".into()));
            };
            if user.disabled {
                self.record_login_failure(
                    input.provider,
                    Some(&existing_ident.user_id),
                    input.audit,
                    "account_disabled",
                )
                .await;
                return Err(CoreError::Unauthorized("Account is disabled".into()));
            }
            if input.roles.sync_existing {
                self.sync_provider_roles_if_changed(
                    uid,
                    input.provider,
                    &input.roles.role_names,
                    input.audit,
                )
                .await?;
            } else {
                self.clear_stale_provider_roles_if_any(
                    uid,
                    input.provider,
                    &input.roles.role_names,
                    input.audit,
                )
                .await?;
            }
            return Ok(uid);
        }

        if !input.auto_provision {
            self.record_login_failure(
                input.provider,
                None,
                input.audit,
                "unlinked_identity_auto_provision_disabled",
            )
            .await;
            return Err(CoreError::Unauthorized(
                "No Marquee account is linked to this identity and auto-provisioning is disabled"
                    .into(),
            ));
        }

        let provider_owned = input.provider.to_string();
        let issuer_owned = issuer.clone();
        let uname_hint = input.username_hint.trim().to_string();
        let meta_json = build_identity_metadata_json(&uname_hint, email.as_deref());
        let desired_roles = input.roles;
        let audit = input.audit.clone();

        let (uid, synced_existing) = self
            .db
            .write_tx(|tx| {
                let provider = provider_owned.clone();
                let issuer = issuer_owned.clone();
                let subject = subject.clone();
                let uname_hint = uname_hint.clone();
                let email = email.clone();
                let meta_json = meta_json.clone();
                let desired_roles = desired_roles.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    // Double-check inside write_tx to handle concurrent first-time logins.
                    if let Some(existing_id) = user_identities::Entity::find()
                        .filter(user_identities::Column::Provider.eq(&provider))
                        .filter(user_identities::Column::ProviderIssuer.eq(&issuer))
                        .filter(user_identities::Column::ProviderSubject.eq(&subject))
                        .one(tx)
                        .await?
                    {
                        let uid: UserId = existing_id.user_id.parse().map_err(|e| {
                            CoreError::Internal(anyhow::anyhow!("Invalid user UUID: {e}"))
                        })?;
                        if let Some(u) = users::Entity::find_by_id(&existing_id.user_id)
                            .one(tx)
                            .await?
                            && u.disabled
                        {
                            return Err(CoreError::Unauthorized("Account is disabled".into()));
                        }
                        return Ok::<(UserId, bool), CoreError>((uid, true));
                    }

                    let candidate = allocate_unique_username(tx, &uname_hint, &provider).await?;
                    let new_uid = UserId::new_v7();
                    let now = Utc::now().fixed_offset();

                    users::ActiveModel {
                        id: Set(new_uid.to_string()),
                        username: Set(candidate.clone()),
                        email: Set(email),
                        password_hash: Set(None),
                        disabled: Set(false),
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

                    user_identities::ActiveModel {
                        user_id: Set(new_uid.to_string()),
                        provider: Set(provider.clone()),
                        provider_issuer: Set(issuer),
                        provider_subject: Set(subject),
                        metadata_json: Set(meta_json),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict("External identity is already linked".into())
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    // When group_role_map is active (`sync_existing`), tag roles with `source = provider`
                    // so subsequent IdP logins keep them in sync; otherwise tag with `source = "manual"`
                    // so admins own them locally in Marquee (IAM-02).
                    let initial_source = if desired_roles.sync_existing {
                        provider.as_str()
                    } else {
                        "manual"
                    };
                    let assigned_role_names = assign_roles_for_source_tx(
                        tx,
                        &new_uid.to_string(),
                        initial_source,
                        &desired_roles.role_names,
                    )
                    .await?;

                    record_audit_tx(
                        tx,
                        Some(&new_uid.to_string()),
                        "auth.auto_provisioned",
                        Some(&provider),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "username": candidate,
                            "role": assigned_role_names.first().cloned(),
                            "roles": assigned_role_names,
                        })),
                    )
                    .await?;

                    Ok((new_uid, false))
                })
            })
            .await?;

        if synced_existing {
            if desired_roles.sync_existing {
                self.sync_provider_roles_if_changed(
                    uid,
                    input.provider,
                    &desired_roles.role_names,
                    input.audit,
                )
                .await?;
            } else {
                self.clear_stale_provider_roles_if_any(
                    uid,
                    input.provider,
                    &desired_roles.role_names,
                    input.audit,
                )
                .await?;
            }
        }

        Ok(uid)
    }

    /// Cleans up stale `source == provider` role rows when an admin clears `group_role_map`
    /// (`sync_existing == false`). If clearing leaves the user with no remaining roles, seeds
    /// `fallback_role_names` as `manual`; never demotes the last usable active Admin (IAM-02).
    async fn clear_stale_provider_roles_if_any(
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
        let changed = self
            .db
            .write_tx(|tx| {
                let uid_str = uid_str.clone();
                let provider = provider_owned.clone();
                let fallback = fallback_owned.clone();
                let audit = audit_owned.clone();
                Box::pin(async move {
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
                    if let Some(admin_role) = roles::Entity::find()
                        .filter(roles::Column::Name.eq(ROLE_ADMIN))
                        .one(tx)
                        .await?
                        && provider_ids.contains(&admin_role.id)
                        && !other_ids.contains(&admin_role.id)
                        && ensure_not_last_admin(tx, user_id).await.is_err()
                    {
                        promoted_manual_admin_id = Some(admin_role.id);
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
                        user_roles::Entity::insert(user_roles::ActiveModel {
                            user_id: Set(uid_str.clone()),
                            role_id: Set(admin_rid),
                            source: Set("manual".to_string()),
                        })
                        .on_conflict(
                            sea_orm::sea_query::OnConflict::columns([
                                user_roles::Column::UserId,
                                user_roles::Column::RoleId,
                                user_roles::Column::Source,
                            ])
                            .do_nothing()
                            .to_owned(),
                        )
                        .exec(tx)
                        .await?;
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
    async fn sync_provider_roles_if_changed(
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
        let changed = self
            .db
            .write_tx(|tx| {
                let uid_str = uid_str.clone();
                let provider = provider_owned.clone();
                let desired_names = desired_names_owned.clone();
                let audit = audit_owned.clone();
                Box::pin(async move {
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
                    if let Some(admin_role) = roles::Entity::find()
                        .filter(roles::Column::Name.eq(ROLE_ADMIN))
                        .one(tx)
                        .await?
                        && current_provider_ids.contains(&admin_role.id)
                        && !desired_ids.contains(&admin_role.id)
                    {
                        let has_admin_from_other_source = all_user_links
                            .iter()
                            .any(|ur| ur.role_id == admin_role.id && ur.source != provider);
                        if !has_admin_from_other_source
                            && ensure_not_last_admin(tx, user_id).await.is_err()
                        {
                            tracing::warn!(
                                provider = %provider,
                                user_id = %uid_str,
                                "Promoting Admin role to manual during external auth role sync to prevent last-admin lockout"
                            );
                            promoted_manual_admin_id = Some(admin_role.id);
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
                        user_roles::Entity::insert(user_roles::ActiveModel {
                            user_id: Set(uid_str.clone()),
                            role_id: Set(admin_rid),
                            source: Set("manual".to_string()),
                        })
                        .on_conflict(
                            sea_orm::sea_query::OnConflict::columns([
                                user_roles::Column::UserId,
                                user_roles::Column::RoleId,
                                user_roles::Column::Source,
                            ])
                            .do_nothing()
                            .to_owned(),
                        )
                        .exec(tx)
                        .await?;
                    }
                    for added_role_id in &added_ids {
                        user_roles::ActiveModel {
                            user_id: Set(uid_str.clone()),
                            role_id: Set(*added_role_id),
                            source: Set(provider.clone()),
                        }
                        .insert(tx)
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

async fn assign_roles_for_source_tx(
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
        user_roles::ActiveModel {
            user_id: Set(user_id.to_string()),
            role_id: Set(role.id),
            source: Set(source.to_string()),
        }
        .insert(tx)
        .await?;
        assigned_names.push(role.name);
    }
    assigned_names.sort();
    Ok(assigned_names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_claim_groups_handles_arrays_csv_and_blanks() {
        let mut map = serde_json::Map::new();
        map.insert(
            "groups".into(),
            json!([" admins ", "", "  ", "media-users", 42]),
        );
        map.insert("csv".into(), json!("alpha, beta , , gamma"));
        map.insert("num".into(), json!(123));

        assert_eq!(
            extract_claim_groups(&map, "groups"),
            vec!["admins".to_string(), "media-users".to_string()]
        );
        assert_eq!(
            extract_claim_groups(&map, "csv"),
            vec!["alpha".to_string(), "beta".to_string(), "gamma".to_string()]
        );
        assert!(extract_claim_groups(&map, "num").is_empty());
        assert!(extract_claim_groups(&map, "   ").is_empty());
    }

    #[test]
    fn resolve_mapped_roles_collects_all_matches_order_independently() {
        let mut map = BTreeMap::new();
        map.insert("everyone".into(), "Viewer".into());
        map.insert("Admins".into(), "Admin".into());
        map.insert("ops".into(), "  ".into());

        let r1 = resolve_mapped_roles(
            &["everyone".into(), "admins".into()],
            &map,
            "User",
        );
        let r2 = resolve_mapped_roles(
            &["admins".into(), "everyone".into()],
            &map,
            "User",
        );
        assert_eq!(r1, r2);
        assert_eq!(r1.role_names, vec!["Admin".to_string(), "Viewer".to_string()]);
        assert!(r1.sync_existing);

        let fallback = resolve_mapped_roles(&["unmapped".into(), "ops".into()], &map, "User");
        assert_eq!(fallback.role_names, vec!["User".to_string()]);
        assert!(fallback.sync_existing);

        let empty_map = BTreeMap::new();
        let no_sync = resolve_mapped_roles(&["admins".into()], &empty_map, "User");
        assert_eq!(no_sync.role_names, vec!["User".to_string()]);
        assert!(!no_sync.sync_existing);
    }

    #[test]
    fn sanitize_username_strips_control_chars_and_falls_back() {
        assert_eq!(sanitize_username_base("  alice\n\t ", "oidc"), "alice");
        assert_eq!(sanitize_username_base("\x00\x07  ", "plex"), "plex_user");
        let long = "a".repeat(100);
        assert_eq!(sanitize_username_base(&long, "oidc").len(), 56);
    }

    #[test]
    fn email_and_subject_validation_enforces_column_bounds_and_controls() {
        assert_eq!(normalize_and_validate_email(Some("   "), "email").unwrap(), None);
        assert_eq!(
            normalize_and_validate_email(Some(" a@b.co "), "email").unwrap(),
            Some("a@b.co".to_string())
        );
        let too_long_email = format!("{}@example.com", "a".repeat(250));
        assert!(normalize_and_validate_email(Some(&too_long_email), "email").is_err());

        assert!(validate_subject("   ", "external_id").is_err());
        assert!(validate_subject("sub\ninject", "external_id").is_err());
        let too_long_sub = "x".repeat(256);
        assert!(validate_subject(&too_long_sub, "external_id").is_err());
    }
}
