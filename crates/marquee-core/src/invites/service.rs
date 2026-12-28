//! Shareable user invite management (`create`, `list`, `preview`, `revoke`).
//!
//! Owns invite code generation/hashing, role/profile/quota snapshot validation, typed
//! `target_plex_*` columns on `user_invites`, and anti-escalation checks.
//! Does *not* own invite redemption or Plex PIN signup flows (`invites::redeem`), nor Core auth
//! tables (`users`, `roles`, `role_permissions`, `user_identities`, `settings`) — delegates all
//! Core reads and live-DB anti-escalation strictly through Core `IamService` and
//! `ExternalAuthService` contracts.
//! Invariants: plaintext invite codes are stored encrypted with per-row AAD and revealed only to
//! callers authorized to grant the invite's role and policy privileges.

use std::collections::{BTreeSet, HashMap};
use std::str::FromStr;

use chrono::{Duration, Utc};
use marquee_db::entities::user_invites;
use marquee_domain::{
    PermissionEffect, QuotaOverrideSpec, RoleId, UserId, UserInviteId,
    UserProfileGrantOverrideSpec,
};
use sea_orm::{ActiveModelTrait, EntityTrait, QueryOrder, QuerySelect, Set};
use secrecy::ExposeSecret;
use serde_json::json;

use super::preview::compute_invite_status;
use super::types::{CreateInviteInput, InviteStatus, UserInviteView};
use super::{InviteService, user_invite_code_aad};
use crate::auth::{
    AuditContext, AuthMethod, AuthPrincipal, ROLE_REQUESTER, normalize_and_validate_email,
    record_audit_tx,
};
use crate::crypto::{generate_opaque_token, sha256_hex};
use crate::error::{CoreError, is_foreign_key_violation};
use crate::external_auth::ExternalAuthService;
use crate::iam::{IamService, ManageRoleOptions, RoleRbacSummary};
use crate::non_empty_trimmed;
use crate::outbox::{OUTBOX_TOPIC_INVITE_EMAIL, OutboxDispatcher, OutboxEventInput};
use crate::requests::{
    CONFIG_KEY_REQUESTS_SETTINGS, RequestSettings, ensure_actor_can_grant_policy_privileges,
    ensure_actor_can_grant_request_policy_conn, validate_and_dedup_user_overrides,
    validate_quota_override,
};

const MAX_LABEL_CHARS: usize = 120;
pub(super) const MAX_USERNAME_CHARS: usize = 64;
const MAX_EXPIRES_HOURS: i64 = 8760;
const MAX_INVITE_USES: i32 = 10_000;
const MAX_LIST_INVITES: u64 = 500;

#[derive(Debug, Clone)]
struct InvitePlexTarget {
    plex_id: String,
    username: Option<String>,
    email: Option<String>,
}

fn invite_grants_auto_approve(overrides: &[UserProfileGrantOverrideSpec]) -> bool {
    overrides
        .iter()
        .any(|ov| ov.effect == PermissionEffect::Grant && ov.auto_approve == Some(true))
}

fn invite_grants_unlimited(quota: &QuotaOverrideSpec) -> bool {
    quota.movie_limit == Some(0) || quota.tv_limit == Some(0)
}

pub(super) fn parse_invite_overrides(
    profile_overrides_json: &str,
    quota_override_json: &str,
) -> Option<(Vec<UserProfileGrantOverrideSpec>, QuotaOverrideSpec)> {
    let overrides: Vec<UserProfileGrantOverrideSpec> =
        serde_json::from_str(profile_overrides_json).ok()?;
    let quota: QuotaOverrideSpec = serde_json::from_str(quota_override_json).ok()?;
    Some((overrides, quota))
}

fn actor_can_grant_role_summary(
    actor_is_admin: bool,
    actor_perms: &BTreeSet<String>,
    role: &RoleRbacSummary,
) -> bool {
    if actor_is_admin {
        return true;
    }
    if role.is_system {
        return false;
    }
    if !actor_perms.contains("system.users")
        && role
            .effective_permissions
            .iter()
            .any(|p| p == "requests.manage" || p.starts_with("system."))
    {
        return false;
    }
    role.effective_permissions
        .iter()
        .all(|p| actor_perms.contains(p))
}

pub(super) fn actor_can_manage_invite_privileges(
    actor: &AuthPrincipal,
    role: Option<&RoleRbacSummary>,
    overrides: &[UserProfileGrantOverrideSpec],
    quota: &QuotaOverrideSpec,
) -> bool {
    let role_ok = role.is_some_and(|r| {
        actor_can_grant_role_summary(actor.is_effective_admin(), &actor.permissions, r)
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
            .limit(MAX_LIST_INVITES)
            .all(conn)
            .await?;

        if rows.is_empty() {
            return Ok(Vec::new());
        }

        let req_settings: RequestSettings = self
            .settings
            .config_store()
            .get_json::<RequestSettings>(CONFIG_KEY_REQUESTS_SETTINGS)
            .await?
            .map(|(_, cfg)| cfg)
            .unwrap_or_default();
        let roles_by_id: HashMap<i64, RoleRbacSummary> = IamService::list_role_summaries_conn(conn)
            .await?
            .into_iter()
            .map(|r| (r.id, r))
            .collect();
        let creator_ids: Vec<String> = rows
            .iter()
            .filter_map(|r| r.created_by_user_id.clone())
            .collect();
        let usernames = IamService::batch_usernames_conn(conn, &creator_ids).await?;
        let has_system_users = actor.has_permission("system.users");

        let now = Utc::now();
        let mut views = Vec::with_capacity(rows.len());
        for row in rows {
            let mut status = compute_invite_status(&row, now);
            if status == InviteStatus::Active
                && !super::verify_inviter_authority_conn(conn, &req_settings, &row).await?
            {
                status = InviteStatus::Revoked;
            }
            let parsed_policies =
                parse_invite_overrides(&row.profile_overrides_json, &row.quota_override_json);
            let (profile_overrides, quota_override, policies_corrupt) = match parsed_policies {
                Some((ov, q)) => (ov, q, false),
                None => (Vec::new(), QuotaOverrideSpec::default(), true),
            };
            let role = roles_by_id.get(&row.role_id);
            let can_reveal_code = if actor.is_effective_admin() {
                true
            } else if policies_corrupt {
                false
            } else if actor_can_manage_invite_privileges(
                actor,
                role,
                &profile_overrides,
                &quota_override,
            ) {
                ensure_actor_can_grant_request_policy_conn(
                    conn,
                    actor,
                    &req_settings,
                    Some(row.role_id),
                    role.is_some_and(|r| r.effective_permissions.contains("requests.auto_approve")),
                    &[],
                    &profile_overrides,
                    quota_override,
                )
                .await
                .is_ok()
            } else {
                false
            };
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
            let target_plex_email = if has_system_users && can_reveal_code {
                row.target_plex_email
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
                target_plex_id: row.target_plex_id,
                target_plex_username: row.target_plex_username,
                target_plex_email,
            });
        }
        Ok(views)
    }

    /// Creates a new shareable invite link with strict live-DB anti-escalation enforcement.
    pub async fn create_invite(
        &self,
        actor: &AuthPrincipal,
        input: CreateInviteInput,
        audit: AuditContext,
    ) -> Result<UserInviteView, CoreError> {
        actor.require_session()?;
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
            && !(1..=MAX_INVITE_USES).contains(&max_u)
        {
            return Err(CoreError::validation(
                format!("max_uses must be between 1 and {MAX_INVITE_USES} (or omitted for unlimited)"),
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

        let label = match input.label.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => {
                if s.chars().any(char::is_control) {
                    return Err(CoreError::validation(
                        "label cannot contain control characters",
                        Some("label"),
                    ));
                }
                Some(s.chars().take(MAX_LABEL_CHARS).collect::<String>())
            }
            None => plex_target.as_ref().map(|t| {
                t.username
                    .clone()
                    .unwrap_or_else(|| format!("Plex {}", t.plex_id))
            }),
        };

        let send_invite_to_email: Option<String> = if input.send_email {
            let candidate = non_empty_trimmed(input.email.as_deref())
                .or_else(|| plex_target.as_ref().and_then(|t| t.email.as_deref()));
            let Some(raw_email) = candidate else {
                return Err(CoreError::validation(
                    "Recipient email address is required when send_email is enabled",
                    Some("email"),
                ));
            };
            let valid_email = marquee_integrations::validate_email_address(raw_email)
                .map_err(|e| CoreError::validation(e.to_string(), Some("email")))?;
            let general = self.settings.get_general().await?;
            let pub_url = general.public_url.trim();
            if !(pub_url.starts_with("http://") || pub_url.starts_with("https://")) {
                return Err(CoreError::validation(
                    "Public URL (starting with http:// or https://) must be configured in Settings -> General to send invitation emails",
                    Some("send_email"),
                ));
            }
            if self.settings.build_smtp_client().await?.is_none() {
                return Err(CoreError::validation(
                    "Outbound SMTP email must be enabled and configured in Settings -> Notifications to send invitation emails",
                    Some("send_email"),
                ));
            }
            Some(valid_email)
        } else {
            None
        };

        let raw_code = generate_opaque_token();
        let code_hash = sha256_hex(&raw_code);
        let now = Utc::now();
        let expires_at = input
            .expires_in_hours
            .map(|h| (now + Duration::hours(h)).fixed_offset());
        let actor_clone = actor.clone();
        let actor_is_scoped_key = matches!(actor.auth_method, AuthMethod::ApiKey { scoped: true });
        let actor_uid = actor.user_id.to_string();
        let actor_username = actor.username.clone();
        let secret_key = self.secret_key.clone();
        let config_store = self.settings.config_store();

        let (inserted, role_name, dedup_overrides) = self
            .db
            .write_tx(|tx| {
                let label = label.clone();
                let raw_code = raw_code.clone();
                let code_hash = code_hash.clone();
                let actor_clone = actor_clone.clone();
                let actor_uid = actor_uid.clone();
                let actor_username = actor_username.clone();
                let send_invite_to_email = send_invite_to_email.clone();
                let secret_key = secret_key.clone();
                let config_store = config_store.clone();
                let profile_overrides = input.profile_overrides.clone();
                let quota_override = input.quota_override;
                let plex_target = plex_target.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    let target_role_id = match input.role_id {
                        Some(rid) => rid.as_i64(),
                        None => IamService::find_role_summary_by_name_conn(tx, ROLE_REQUESTER)
                            .await?
                            .ok_or_else(|| {
                                CoreError::Internal(anyhow::anyhow!(
                                    "Built-in Requester role is missing"
                                ))
                            })?
                            .id,
                    };

                    // Canonical lock order matching delete_role: roles -> user_invites.
                    IamService::lock_role_row_tx(tx, target_role_id).await?;

                    let (_live_actor_opt, target_role) = IamService::ensure_actor_can_manage_role_tx(
                        tx,
                        Some(actor_clone.user_id),
                        Some(&actor_clone.permissions),
                        actor_is_scoped_key,
                        target_role_id,
                        ManageRoleOptions {
                            required_any_perms: &["system.users", "requests.manage"],
                            forbid_non_admin_system_roles: true,
                            forbid_self_held_role: false,
                            block_moderator_privileged_roles: true,
                        },
                    )
                    .await?;
                    let live_actor =
                        IamService::resolve_live_principal_tx(tx, &actor_clone).await?;

                    if let Some(ref target) = plex_target
                        && ExternalAuthService::has_login_identity_tx(tx, "plex", &target.plex_id)
                            .await?
                    {
                        return Err(CoreError::Conflict(
                            "This Plex user already has a Marquee account".into(),
                        ));
                    }

                    let dedup_overrides =
                        validate_and_dedup_user_overrides(tx, profile_overrides).await?;
                    let req_settings: RequestSettings = config_store
                        .get_json_tx(tx, CONFIG_KEY_REQUESTS_SETTINGS)
                        .await?
                        .unwrap_or_default();
                    ensure_actor_can_grant_request_policy_conn(
                        tx,
                        &live_actor,
                        &req_settings,
                        Some(target_role.id),
                        target_role
                            .effective_permissions
                            .contains("requests.auto_approve"),
                        &[],
                        &dedup_overrides,
                        quota_override,
                    )
                    .await?;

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
                        target_plex_id: Set(plex_target.as_ref().map(|t| t.plex_id.clone())),
                        target_plex_username: Set(
                            plex_target.as_ref().and_then(|t| t.username.clone()),
                        ),
                        target_plex_email: Set(plex_target.as_ref().and_then(|t| t.email.clone())),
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
                    .await
                    .map_err(|e| {
                        if is_foreign_key_violation(&e) {
                            CoreError::NotFound("Target role no longer exists".into())
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    let aad = user_invite_code_aad(created.id);
                    let enc = secret_key
                        .encrypt_with_aad(&raw_code, aad.as_bytes())
                        .map_err(CoreError::Internal)?;
                    let mut active: user_invites::ActiveModel = created.into();
                    active.code_enc = Set(Some(enc));
                    let updated = active.update(tx).await?;

                    if let Some(ref recipient_email) = send_invite_to_email {
                        OutboxDispatcher::enqueue_in_tx(
                            tx,
                            OutboxEventInput {
                                topic: OUTBOX_TOPIC_INVITE_EMAIL.to_string(),
                                dedup_key: Some(format!("invite_email:{}", updated.id)),
                                payload: json!({
                                    "invite_id": updated.id,
                                    "recipient_email": recipient_email,
                                    "role_name": target_role.name,
                                    "invited_by": actor_username,
                                }),
                            },
                        )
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
            target_plex_id: inserted.target_plex_id,
            target_plex_username: inserted.target_plex_username,
            target_plex_email: inserted.target_plex_email,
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
        actor.require_session()?;
        if !actor.has_permission("system.users") && !actor.has_permission("requests.manage") {
            return Err(CoreError::Forbidden(
                "Revoking invites requires 'system.users' or 'requests.manage' permission".into(),
            ));
        }
        let actor_clone = actor.clone();
        let actor_is_scoped_key = matches!(actor.auth_method, AuthMethod::ApiKey { scoped: true });
        let actor_uid = actor.user_id.to_string();
        let config_store = self.settings.config_store();
        self.db
            .write_tx(|tx| {
                let actor = actor_clone.clone();
                let actor_uid = actor_uid.clone();
                let audit = audit.clone();
                let config_store = config_store.clone();
                Box::pin(async move {
                    let Some(peek_role_id) = user_invites::Entity::find_by_id(invite_id.as_i64())
                        .select_only()
                        .column(user_invites::Column::RoleId)
                        .into_tuple::<i64>()
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Invite {} not found",
                            invite_id.as_i64()
                        )));
                    };
                    IamService::lock_role_row_tx(tx, peek_role_id).await?;
                    // Canonical PG lock order matching delete_user: roles -> users -> advisory -> user_invites.
                    IamService::lock_users_sorted_tx(tx, &[actor.user_id]).await?;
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

                    let (_live_actor_opt, _role) = IamService::ensure_actor_can_manage_role_tx(
                        tx,
                        Some(actor.user_id),
                        Some(&actor.permissions),
                        actor_is_scoped_key,
                        row.role_id,
                        ManageRoleOptions {
                            required_any_perms: &["system.users", "requests.manage"],
                            forbid_non_admin_system_roles: true,
                            forbid_self_held_role: false,
                            block_moderator_privileged_roles: true,
                        },
                    )
                    .await?;
                    let live_actor = IamService::resolve_live_principal_tx(tx, &actor).await?;

                    if !live_actor.is_effective_admin() {
                        let Some((profile_overrides, quota_override)) = parse_invite_overrides(
                            &row.profile_overrides_json,
                            &row.quota_override_json,
                        ) else {
                            return Err(CoreError::Forbidden(
                                "Cannot revoke an invite with unreadable policy overrides".into(),
                            ));
                        };
                        let req_settings: RequestSettings = config_store
                            .get_json_tx(tx, CONFIG_KEY_REQUESTS_SETTINGS)
                            .await?
                            .unwrap_or_default();
                        ensure_actor_can_grant_request_policy_conn(
                            tx,
                            &live_actor,
                            &req_settings,
                            Some(row.role_id),
                            false,
                            &[],
                            &profile_overrides,
                            quota_override,
                        )
                        .await
                        .map_err(|_| {
                            CoreError::Forbidden(
                                "Cannot revoke an invite granting privileges you do not hold"
                                    .into(),
                            )
                        })?;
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
}
