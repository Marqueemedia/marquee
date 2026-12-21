//! Shareable user invite management (`create`, `list`, `preview`, `revoke`, `delete`).
//!
//! Owns invite code generation/hashing, role/profile/quota snapshot validation, and anti-escalation
//! checks. Does *not* own invite redemption or Plex PIN signup flows (`invites::redeem`).
//! Invariants: plaintext invite codes are returned only at creation (stored as SHA-256 hashes);
//! revoking/creating invites enforces RBAC anti-escalation so callers cannot grant higher privileges.

use std::collections::HashMap;
use std::str::FromStr;

use chrono::{Duration, Utc};
use marquee_db::entities::{
    role_permissions, roles, settings as settings_entity, user_identities, user_invites, users,
};
use marquee_domain::{
    PermissionEffect, QuotaOverrideSpec, RoleId, UserId, UserInviteId,
    UserProfileGrantOverrideSpec,
    permissions::{RolePolicy, expand_role_permissions},
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::types::{CreateInviteInput, InviteStatus, PublicInvitePreview, UserInviteView};
use super::{InviteService, user_invite_code_aad};
use crate::auth::{
    AuditContext, AuthPrincipal, ROLE_REQUESTER, normalize_and_validate_email, record_audit_tx,
};
use crate::crypto::{generate_opaque_token, sha256_hex};
use crate::error::CoreError;
use crate::requests::{
    ensure_actor_can_grant_policy_privileges, validate_and_dedup_user_overrides,
    validate_quota_override,
};

const MAX_LABEL_CHARS: usize = 120;
pub(super) const MAX_USERNAME_CHARS: usize = 64;
const MAX_EXPIRES_HOURS: i64 = 8760;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct InvitePlexTarget {
    pub plex_id: String,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
}

pub(super) fn invite_plex_target_key(invite_id: i64) -> String {
    format!("invite.target_plex.{invite_id}")
}

pub(super) async fn load_invite_plex_target<C: sea_orm::ConnectionTrait>(
    conn: &C,
    invite_id: i64,
) -> Result<Option<InvitePlexTarget>, CoreError> {
    let key = invite_plex_target_key(invite_id);
    let Some(row) = settings_entity::Entity::find_by_id(key).one(conn).await? else {
        return Ok(None);
    };
    Ok(serde_json::from_str::<InvitePlexTarget>(&row.value_text).ok())
}

pub(super) fn non_empty_trimmed(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

pub(super) fn compute_invite_status(
    row: &user_invites::Model,
    now: chrono::DateTime<Utc>,
) -> InviteStatus {
    if row.revoked_at.is_some() {
        return InviteStatus::Revoked;
    }
    if let Some(exp) = row.expires_at
        && exp.with_timezone(&Utc) <= now
    {
        return InviteStatus::Expired;
    }
    if let Some(max_u) = row.max_uses
        && row.uses_count >= max_u
    {
        return InviteStatus::UsedUp;
    }
    InviteStatus::Active
}

fn invite_grants_auto_approve(overrides: &[UserProfileGrantOverrideSpec]) -> bool {
    overrides
        .iter()
        .any(|ov| ov.effect == PermissionEffect::Grant && ov.auto_approve == Some(true))
}

fn invite_grants_unlimited(quota: &QuotaOverrideSpec) -> bool {
    quota.movie_limit == Some(0) || quota.tv_limit == Some(0)
}

fn actor_can_grant_role(
    actor_is_admin: bool,
    actor_perms: &std::collections::BTreeSet<String>,
    role: &roles::Model,
    role_perms: &[String],
) -> bool {
    if actor_is_admin {
        return true;
    }
    if role.is_system {
        return false;
    }
    let expanded = expand_role_permissions(&RolePolicy {
        name: role.name.clone(),
        is_system: role.is_system,
        permissions: role_perms.to_vec(),
    });
    // Moderators with `requests.manage` but without `system.users` cannot mint or manage
    // peer moderator/admin invites granting `requests.manage` or `system.*` (F-14).
    if !actor_perms.contains("system.users")
        && expanded
            .iter()
            .any(|p| p == "requests.manage" || p.starts_with("system."))
    {
        return false;
    }
    expanded.iter().all(|p| actor_perms.contains(p))
}

fn actor_can_manage_invite_privileges(
    actor: &AuthPrincipal,
    role: Option<&roles::Model>,
    role_perms: &[String],
    overrides: &[UserProfileGrantOverrideSpec],
    quota: &QuotaOverrideSpec,
) -> bool {
    let role_ok = role.is_some_and(|r| {
        actor_can_grant_role(actor.is_effective_admin(), &actor.permissions, r, role_perms)
    });
    if !role_ok {
        return false;
    }
    ensure_actor_can_grant_policy_privileges(
        actor,
        invite_grants_auto_approve(overrides),
        invite_grants_unlimited(quota),
    )
    .is_ok()
}

impl InviteService {
    /// Lists all invites (newest first) for admin management (`ReadDb`).
    /// Redacts decrypted `code` for any invite targeting a role or policy privilege the caller
    /// cannot grant (preventing non-Admin moderators from stealing higher-privilege invite codes).
    pub async fn list_invites(
        &self,
        actor: &AuthPrincipal,
    ) -> Result<Vec<UserInviteView>, CoreError> {
        if !actor.has_permission("system.users") && !actor.has_permission("requests.manage") {
            return Err(CoreError::Forbidden(
                "Viewing invites requires 'system.users' or 'requests.manage' permission".into(),
            ));
        }
        let conn = self.db.read().conn();
        let rows = user_invites::Entity::find()
            .order_by_desc(user_invites::Column::CreatedAt)
            .order_by_desc(user_invites::Column::Id)
            .all(conn)
            .await?;

        if rows.is_empty() {
            return Ok(Vec::new());
        }

        let roles_by_id: HashMap<i64, roles::Model> = roles::Entity::find()
            .all(conn)
            .await?
            .into_iter()
            .map(|r| (r.id, r))
            .collect();
        let mut perms_by_role: HashMap<i64, Vec<String>> = HashMap::new();
        for rp in role_permissions::Entity::find().all(conn).await? {
            perms_by_role.entry(rp.role_id).or_default().push(rp.permission);
        }
        let creator_ids: Vec<String> = rows
            .iter()
            .filter_map(|r| r.created_by_user_id.clone())
            .collect();
        let usernames: HashMap<String, String> = if creator_ids.is_empty() {
            HashMap::new()
        } else {
            users::Entity::find()
                .filter(users::Column::Id.is_in(creator_ids))
                .all(conn)
                .await?
                .into_iter()
                .map(|u| (u.id, u.username))
                .collect()
        };

        let target_keys: Vec<String> = rows.iter().map(|r| invite_plex_target_key(r.id)).collect();
        let targets_by_key: HashMap<String, InvitePlexTarget> = settings_entity::Entity::find()
            .filter(settings_entity::Column::Key.is_in(target_keys))
            .all(conn)
            .await?
            .into_iter()
            .filter_map(|s| {
                serde_json::from_str::<InvitePlexTarget>(&s.value_text)
                    .ok()
                    .map(|t| (s.key, t))
            })
            .collect();

        let now = Utc::now();
        let mut views = Vec::with_capacity(rows.len());
        for row in rows {
            let status = compute_invite_status(&row, now);
            let profile_overrides: Vec<UserProfileGrantOverrideSpec> =
                serde_json::from_str(&row.profile_overrides_json).unwrap_or_default();
            let quota_override: QuotaOverrideSpec =
                serde_json::from_str(&row.quota_override_json).unwrap_or_default();
            let role = roles_by_id.get(&row.role_id);
            let rperms = perms_by_role
                .get(&row.role_id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let can_reveal_code = actor_can_manage_invite_privileges(
                actor,
                role,
                rperms,
                &profile_overrides,
                &quota_override,
            );
            let code = if status == InviteStatus::Active && can_reveal_code {
                row.code_enc.as_deref().and_then(|enc| {
                    let aad = user_invite_code_aad(row.id);
                    self.secret_key
                        .decrypt_with_aad(enc, aad.as_bytes())
                        .ok()
                        .map(|s| s.expose_secret().to_string())
                })
            } else {
                None
            };
            let created_by_username = row
                .created_by_user_id
                .as_ref()
                .and_then(|uid| usernames.get(uid).cloned());
            let created_by_user_id = row
                .created_by_user_id
                .as_deref()
                .and_then(|s| UserId::from_str(s).ok());
            let target = targets_by_key.get(&invite_plex_target_key(row.id));
            views.push(UserInviteView {
                id: UserInviteId::new(row.id),
                code,
                label: row.label,
                role_id: RoleId::new(row.role_id),
                role_name: role
                    .map(|r| r.name.clone())
                    .unwrap_or_else(|| format!("Role #{}", row.role_id)),
                allow_local: row.allow_local,
                allow_plex: row.allow_plex,
                profile_overrides,
                quota_override,
                plex_auto_request_movies: row.plex_auto_request_movies,
                plex_auto_request_tv: row.plex_auto_request_tv,
                max_uses: row.max_uses,
                uses_count: row.uses_count,
                expires_at: row.expires_at.map(|dt| dt.with_timezone(&Utc)),
                revoked_at: row.revoked_at.map(|dt| dt.with_timezone(&Utc)),
                status,
                created_by_user_id,
                created_by_username,
                created_at: row.created_at.with_timezone(&Utc),
                target_plex_id: target.map(|t| t.plex_id.clone()),
                target_plex_username: target.and_then(|t| t.username.clone()),
                target_plex_email: target.and_then(|t| t.email.clone()),
            });
        }
        Ok(views)
    }

    /// Creates a new shareable invite link with strict anti-escalation enforcement.
    pub async fn create_invite(
        &self,
        actor: &AuthPrincipal,
        input: CreateInviteInput,
        audit: AuditContext,
    ) -> Result<UserInviteView, CoreError> {
        if !actor.has_permission("system.users") && !actor.has_permission("requests.manage") {
            return Err(CoreError::Forbidden(
                "Creating invites requires 'system.users' or 'requests.manage' permission".into(),
            ));
        }
        if !input.allow_local && !input.allow_plex {
            return Err(CoreError::validation(
                "Invite must allow at least one sign-up method (Local or Plex)",
                Some("allow_local"),
            ));
        }
        let auth_cfg = self.settings.get_auth().await?.settings;
        if input.allow_plex && !auth_cfg.plex.enabled {
            return Err(CoreError::validation(
                "Plex authentication must be enabled in Auth Settings before allowing Plex sign-up on invites",
                Some("allow_plex"),
            ));
        }
        if input.allow_local && !auth_cfg.local_auth_enabled {
            return Err(CoreError::validation(
                "Local password authentication is disabled in Auth Settings",
                Some("allow_local"),
            ));
        }
        if let Some(max_u) = input.max_uses
            && max_u <= 0
        {
            return Err(CoreError::validation(
                "max_uses must be >= 1 (or omitted for unlimited)",
                Some("max_uses"),
            ));
        }
        if let Some(hrs) = input.expires_in_hours
            && !(1..=MAX_EXPIRES_HOURS).contains(&hrs)
        {
            return Err(CoreError::validation(
                format!("expires_in_hours must be between 1 and {MAX_EXPIRES_HOURS}"),
                Some("expires_in_hours"),
            ));
        }
        validate_quota_override(&input.quota_override)?;
        ensure_actor_can_grant_policy_privileges(
            actor,
            invite_grants_auto_approve(&input.profile_overrides),
            invite_grants_unlimited(&input.quota_override),
        )?;

        let plex_target: Option<InvitePlexTarget> = if let Some(pid) =
            non_empty_trimmed(input.target_plex_id.as_deref())
        {
            if pid.len() > 128 || pid.chars().any(char::is_control) {
                return Err(CoreError::validation(
                    "Invalid target_plex_id",
                    Some("target_plex_id"),
                ));
            }
            let target_email = normalize_and_validate_email(
                input.target_plex_email.as_deref(),
                "target_plex_email",
            )?;
            let target_username = non_empty_trimmed(input.target_plex_username.as_deref())
                .map(|s| s.chars().take(MAX_USERNAME_CHARS).collect::<String>());
            Some(InvitePlexTarget {
                plex_id: pid.to_string(),
                username: target_username,
                email: target_email,
            })
        } else {
            None
        };

        // Plex-targeted invites MUST use Plex OAuth (no local password signup, F-14/FED-07)
        // and are always personal single-use invites.
        if plex_target.is_some() {
            if input.allow_local {
                return Err(CoreError::validation(
                    "Plex-targeted invites require Plex sign-up and cannot allow local password sign-up",
                    Some("allow_local"),
                ));
            }
            if !input.allow_plex {
                return Err(CoreError::validation(
                    "Plex-targeted invites must allow Plex sign-up",
                    Some("allow_plex"),
                ));
            }
        }
        let effective_max_uses = if plex_target.is_some() {
            Some(1)
        } else {
            input.max_uses
        };

        let label = input
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(MAX_LABEL_CHARS).collect::<String>())
            .or_else(|| {
                plex_target.as_ref().map(|t| {
                    t.username
                        .clone()
                        .unwrap_or_else(|| format!("Plex {}", t.plex_id))
                })
            });

        let raw_code = generate_opaque_token();
        let code_hash = sha256_hex(&raw_code);
        let now = Utc::now();
        let expires_at = input
            .expires_in_hours
            .map(|h| (now + Duration::hours(h)).fixed_offset());
        let actor_id = actor.user_id;
        let actor_perms = actor.permissions.clone();
        let actor_uid = actor.user_id.to_string();
        let actor_username = actor.username.clone();
        let secret_key = self.secret_key.clone();

        let (inserted, role_name, dedup_overrides) = self
            .db
            .write_tx(|tx| {
                let label = label.clone();
                let raw_code = raw_code.clone();
                let code_hash = code_hash.clone();
                let actor_perms = actor_perms.clone();
                let actor_uid = actor_uid.clone();
                let secret_key = secret_key.clone();
                let profile_overrides = input.profile_overrides.clone();
                let quota_override = input.quota_override;
                let plex_target = plex_target.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    let live_actor = crate::iam::users::resolve_actor_context_tx(
                        tx,
                        Some(actor_id),
                        Some(&actor_perms),
                    )
                    .await?
                    .ok_or_else(|| CoreError::Forbidden("Acting user does not exist".into()))?;
                    if !live_actor.permissions.contains("system.users")
                        && !live_actor.permissions.contains("requests.manage")
                    {
                        return Err(CoreError::Forbidden(
                            "Creating invites requires 'system.users' or 'requests.manage' permission"
                                .into(),
                        ));
                    }
                    crate::requests::policy::ensure_actor_can_grant_policy_privileges_from_parts(
                        live_actor.is_effective_admin,
                        &live_actor.permissions,
                        invite_grants_auto_approve(&profile_overrides),
                        invite_grants_unlimited(&quota_override),
                    )?;

                    if let Some(ref target) = plex_target
                        && user_identities::Entity::find()
                            .filter(user_identities::Column::Provider.eq("plex"))
                            .filter(user_identities::Column::ProviderSubject.eq(&target.plex_id))
                            .one(tx)
                            .await?
                            .is_some()
                    {
                        return Err(CoreError::Conflict(
                            "This Plex user already has a Marquee account".into(),
                        ));
                    }

                    let target_role = match input.role_id {
                        Some(rid) => roles::Entity::find_by_id(rid.as_i64())
                            .one(tx)
                            .await?
                            .ok_or_else(|| {
                                CoreError::NotFound(format!("Role {} not found", rid.as_i64()))
                            })?,
                        None => roles::Entity::find()
                            .filter(roles::Column::Name.eq(ROLE_REQUESTER))
                            .one(tx)
                            .await?
                            .ok_or_else(|| {
                                CoreError::Internal(anyhow::anyhow!(
                                    "Built-in Requester role is missing"
                                ))
                            })?,
                    };

                    // Live-DB anti-escalation (F-14): non-Admin actors cannot invite to system
                    // roles, peer Moderator roles (without `system.users`), or roles granting
                    // permissions they do not hold.
                    if !live_actor.is_effective_admin {
                        let role_perm_rows: Vec<String> = role_permissions::Entity::find()
                            .filter(role_permissions::Column::RoleId.eq(target_role.id))
                            .all(tx)
                            .await?
                            .into_iter()
                            .map(|rp| rp.permission)
                            .collect();
                        if !actor_can_grant_role(
                            false,
                            &live_actor.permissions,
                            &target_role,
                            &role_perm_rows,
                        ) {
                            return Err(CoreError::Forbidden(
                                "Cannot create an invite granting roles or permissions you do not hold"
                                    .into(),
                            ));
                        }
                    }

                    let dedup_overrides =
                        validate_and_dedup_user_overrides(tx, profile_overrides).await?;
                    let overrides_json = serde_json::to_string(&dedup_overrides)
                        .map_err(|e| CoreError::Internal(anyhow::anyhow!(e)))?;
                    let quota_json = serde_json::to_string(&quota_override)
                        .map_err(|e| CoreError::Internal(anyhow::anyhow!(e)))?;
                    let now_fixed = now.fixed_offset();

                    let created = user_invites::ActiveModel {
                        code_hash: Set(code_hash),
                        code_enc: Set(None),
                        label: Set(label.clone()),
                        role_id: Set(target_role.id),
                        allow_local: Set(input.allow_local),
                        allow_plex: Set(input.allow_plex),
                        profile_overrides_json: Set(overrides_json),
                        quota_override_json: Set(quota_json),
                        plex_auto_request_movies: Set(input.plex_auto_request_movies),
                        plex_auto_request_tv: Set(input.plex_auto_request_tv),
                        max_uses: Set(effective_max_uses),
                        uses_count: Set(0),
                        expires_at: Set(expires_at),
                        revoked_at: Set(None),
                        created_by_user_id: Set(Some(actor_uid.clone())),
                        created_at: Set(now_fixed),
                        updated_at: Set(now_fixed),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    let aad = user_invite_code_aad(created.id);
                    let enc = secret_key
                        .encrypt_with_aad(&raw_code, aad.as_bytes())
                        .map_err(CoreError::Internal)?;
                    let mut active: user_invites::ActiveModel = created.into();
                    active.code_enc = Set(Some(enc));
                    let updated = active.update(tx).await?;

                    if let Some(ref target) = plex_target {
                        let target_json = serde_json::to_string(target)
                            .map_err(|e| CoreError::Internal(anyhow::anyhow!(e)))?;
                        settings_entity::Entity::insert(settings_entity::ActiveModel {
                            key: Set(invite_plex_target_key(updated.id)),
                            schema_version: Set(1),
                            value_text: Set(target_json),
                            encrypted: Set(false),
                            updated_at: Set(now_fixed),
                        })
                        .on_conflict(
                            sea_orm::sea_query::OnConflict::column(settings_entity::Column::Key)
                                .update_columns([
                                    settings_entity::Column::ValueText,
                                    settings_entity::Column::UpdatedAt,
                                ])
                                .to_owned(),
                        )
                        .exec(tx)
                        .await?;
                    }

                    record_audit_tx(
                        tx,
                        Some(&actor_uid),
                        "invites.created",
                        Some("invite"),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "invite_id": updated.id,
                            "role": target_role.name,
                            "label": label,
                            "allow_local": input.allow_local,
                            "allow_plex": input.allow_plex,
                            "max_uses": effective_max_uses,
                            "target_plex_id": plex_target.as_ref().map(|t| t.plex_id.as_str()),
                        })),
                    )
                    .await?;

                    Ok::<_, CoreError>((updated, target_role.name, dedup_overrides))
                })
            })
            .await?;

        Ok(UserInviteView {
            id: UserInviteId::new(inserted.id),
            code: Some(raw_code),
            label: inserted.label,
            role_id: RoleId::new(inserted.role_id),
            role_name,
            allow_local: inserted.allow_local,
            allow_plex: inserted.allow_plex,
            profile_overrides: dedup_overrides,
            quota_override: input.quota_override,
            plex_auto_request_movies: inserted.plex_auto_request_movies,
            plex_auto_request_tv: inserted.plex_auto_request_tv,
            max_uses: inserted.max_uses,
            uses_count: inserted.uses_count,
            expires_at: inserted.expires_at.map(|dt| dt.with_timezone(&Utc)),
            revoked_at: None,
            status: InviteStatus::Active,
            created_by_user_id: Some(actor.user_id),
            created_by_username: Some(actor_username),
            created_at: inserted.created_at.with_timezone(&Utc),
            target_plex_id: plex_target.as_ref().map(|t| t.plex_id.clone()),
            target_plex_username: plex_target.as_ref().and_then(|t| t.username.clone()),
            target_plex_email: plex_target.as_ref().and_then(|t| t.email.clone()),
        })
    }

    /// Revokes an invite and clears its stored encrypted code.
    /// Non-Admin actors cannot revoke invites targeting roles or policy privileges (auto-approve,
    /// unlimited quota) they do not themselves hold.
    pub async fn revoke_invite(
        &self,
        actor: &AuthPrincipal,
        invite_id: UserInviteId,
        audit: AuditContext,
    ) -> Result<(), CoreError> {
        if !actor.has_permission("system.users") && !actor.has_permission("requests.manage") {
            return Err(CoreError::Forbidden(
                "Revoking invites requires 'system.users' or 'requests.manage' permission".into(),
            ));
        }
        let actor_clone = actor.clone();
        let actor_uid = actor.user_id.to_string();
        self.db
            .write_tx(|tx| {
                let actor = actor_clone.clone();
                let actor_uid = actor_uid.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    let lock_key = format!("marquee:invite:{}", invite_id.as_i64());
                    marquee_db::acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;

                    let Some(row) = user_invites::Entity::find_by_id(invite_id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Invite {} not found",
                            invite_id.as_i64()
                        )));
                    };

                    let live_actor = crate::iam::users::resolve_actor_context_tx(
                        tx,
                        Some(actor.user_id),
                        Some(&actor.permissions),
                    )
                    .await?
                    .ok_or_else(|| CoreError::Forbidden("Acting user does not exist".into()))?;
                    if !live_actor.permissions.contains("system.users")
                        && !live_actor.permissions.contains("requests.manage")
                    {
                        return Err(CoreError::Forbidden(
                            "Revoking invites requires 'system.users' or 'requests.manage' permission"
                                .into(),
                        ));
                    }

                    if !live_actor.is_effective_admin {
                        let target_role = roles::Entity::find_by_id(row.role_id)
                            .one(tx)
                            .await?;
                        let role_perms: Vec<String> = role_permissions::Entity::find()
                            .filter(role_permissions::Column::RoleId.eq(row.role_id))
                            .all(tx)
                            .await?
                            .into_iter()
                            .map(|rp| rp.permission)
                            .collect();
                        let profile_overrides: Vec<UserProfileGrantOverrideSpec> =
                            serde_json::from_str(&row.profile_overrides_json).unwrap_or_default();
                        let quota_override: QuotaOverrideSpec =
                            serde_json::from_str(&row.quota_override_json).unwrap_or_default();
                        let role_ok = target_role.as_ref().is_some_and(|r| {
                            actor_can_grant_role(false, &live_actor.permissions, r, &role_perms)
                        });
                        let policy_ok =
                            crate::requests::policy::ensure_actor_can_grant_policy_privileges_from_parts(
                                false,
                                &live_actor.permissions,
                                invite_grants_auto_approve(&profile_overrides),
                                invite_grants_unlimited(&quota_override),
                            )
                            .is_ok();
                        if !role_ok || !policy_ok {
                            return Err(CoreError::Forbidden(
                                "Cannot revoke an invite granting privileges you do not hold"
                                    .into(),
                            ));
                        }
                    }

                    let now = Utc::now().fixed_offset();
                    let mut active: user_invites::ActiveModel = row.into();
                    active.revoked_at = Set(Some(now));
                    active.code_enc = Set(None);
                    active.updated_at = Set(now);
                    active.update(tx).await?;

                    record_audit_tx(
                        tx,
                        Some(&actor_uid),
                        "invites.revoked",
                        Some("invite"),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({ "invite_id": invite_id.as_i64() })),
                    )
                    .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await
    }

    /// Public invite validation & preview (`ReadDb` only).
    pub async fn preview_invite(&self, raw_code: &str) -> Result<PublicInvitePreview, CoreError> {
        let code = raw_code.trim();
        if code.is_empty() || code.len() > 128 {
            return Err(CoreError::NotFound("Invite not found".into()));
        }
        let hash = sha256_hex(code);
        let conn = self.db.read().conn();
        let Some(row) = user_invites::Entity::find()
            .filter(user_invites::Column::CodeHash.eq(&hash))
            .one(conn)
            .await?
        else {
            return Err(CoreError::NotFound("Invite not found".into()));
        };

        let role_name = roles::Entity::find_by_id(row.role_id)
            .one(conn)
            .await?
            .map(|r| r.name)
            .unwrap_or_else(|| ROLE_REQUESTER.to_string());
        let status = compute_invite_status(&row, Utc::now());
        let remaining_uses = row.max_uses.map(|m| (m - row.uses_count).max(0));

        let auth_cfg = self.settings.get_auth().await?.settings;
        let plex_target = load_invite_plex_target(conn, row.id).await?;
        let allow_local = row.allow_local && auth_cfg.local_auth_enabled && plex_target.is_none();
        let allow_plex = row.allow_plex && auth_cfg.plex.enabled;

        Ok(PublicInvitePreview {
            valid: status == InviteStatus::Active && (allow_local || allow_plex),
            status,
            label: row.label,
            role_name,
            allow_local,
            allow_plex,
            expires_at: row.expires_at.map(|dt| dt.with_timezone(&Utc)),
            remaining_uses,
            target_plex_username: plex_target.as_ref().and_then(|t| t.username.clone()),
            target_plex_email: plex_target.as_ref().and_then(|t| t.email.clone()),
            is_plex_targeted: plex_target.is_some(),
        })
    }
}
