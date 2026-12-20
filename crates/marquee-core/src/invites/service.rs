use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use chrono::{Duration, Utc};
use marquee_db::entities::{
    quality_profiles, role_permissions, roles, settings as settings_entity, user_identities,
    user_invites, user_request_profile_grants, user_request_quotas, user_roles, users,
};
use marquee_domain::{
    PermissionEffect, QuotaOverrideSpec, RoleId, UserId, UserInviteId,
    UserProfileGrantOverrideSpec,
};
use marquee_integrations::http::{
    DEFAULT_MAX_RESPONSE_BYTES, read_limited_json, redact_urls_in_text, reject_cloud_metadata_url,
};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, Set,
};
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::types::{
    AcceptLocalInviteInput, CreateInviteInput, InviteStatus, PublicInvitePreview, UserInviteView,
};
use super::{InviteService, PendingPlexInvitePin, user_invite_code_aad};
use crate::auth::{
    AuditContext, AuthPrincipal, ROLE_REQUESTER, normalize_and_validate_email, record_audit_tx,
};
use crate::crypto::{MAX_PASSWORD_BYTES, generate_opaque_token, hash_password, sha256_hex};
use crate::error::{CoreError, is_unique_violation};
use crate::external_auth::identity::{allocate_unique_username, build_identity_metadata_json};
use crate::external_auth::{
    PlexLoginPinResponse, PlexLoginPollResponse, plex_identity_token_aad,
};
use crate::requests::{validate_and_dedup_user_overrides, validate_quota_override};

const MAX_LABEL_CHARS: usize = 120;
const MIN_USERNAME_CHARS: usize = 2;
const MAX_USERNAME_CHARS: usize = 64;
const MIN_PASSWORD_CHARS: usize = 8;
const MAX_EXPIRES_HOURS: i64 = 8760;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InvitePlexTarget {
    plex_id: String,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    email: Option<String>,
}

fn invite_plex_target_key(invite_id: i64) -> String {
    format!("invite.target_plex.{invite_id}")
}

async fn load_invite_plex_target<C: sea_orm::ConnectionTrait>(
    conn: &C,
    invite_id: i64,
) -> Result<Option<InvitePlexTarget>, CoreError> {
    let key = invite_plex_target_key(invite_id);
    let Some(row) = settings_entity::Entity::find_by_id(key).one(conn).await? else {
        return Ok(None);
    };
    Ok(serde_json::from_str::<InvitePlexTarget>(&row.value_text).ok())
}

#[derive(Deserialize)]
struct PlexPinResponseBody {
    id: i64,
    code: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlexPinPollBody {
    auth_token: Option<String>,
}

#[derive(Deserialize)]
struct PlexUser {
    id: i64,
    username: Option<String>,
    title: Option<String>,
    email: Option<String>,
}

fn non_empty_trimmed(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn with_plex_headers(
    req: reqwest::RequestBuilder,
    client_identifier: &str,
    auth_token: Option<&str>,
) -> reqwest::RequestBuilder {
    let req = req
        .header("Accept", "application/json")
        .header("X-Plex-Product", "Marquee")
        .header("X-Plex-Version", env!("CARGO_PKG_VERSION"))
        .header("X-Plex-Client-Identifier", client_identifier);
    match auth_token {
        Some(tok) => req.header("X-Plex-Token", tok),
        None => req,
    }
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
    role_perms.iter().all(|p| actor_perms.contains(p))
}

impl InviteService {
    /// Lists all invites (newest first) for admin management (`ReadDb`).
    /// Redacts decrypted `code` for any invite targeting a role with privileges the caller
    /// cannot grant (preventing non-Admin moderators from stealing Admin invite codes).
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

        let actor_is_admin = actor.is_effective_admin();
        let now = Utc::now();
        let mut views = Vec::with_capacity(rows.len());
        for row in rows {
            let status = compute_invite_status(&row, now);
            let profile_overrides: Vec<UserProfileGrantOverrideSpec> =
                serde_json::from_str(&row.profile_overrides_json).unwrap_or_default();
            let quota_override: QuotaOverrideSpec =
                serde_json::from_str(&row.quota_override_json).unwrap_or_default();
            let grants_auto_approve = profile_overrides.iter().any(|ov| {
                ov.effect == marquee_domain::PermissionEffect::Grant
                    && ov.auto_approve == Some(true)
            });
            let grants_unlimited =
                quota_override.movie_limit == Some(0) || quota_override.tv_limit == Some(0);
            let actor_can_auto = actor_is_admin
                || actor.has_permission("requests.auto_approve")
                || (actor.has_permission("requests.manage")
                    && actor.has_permission("library.manage"));
            let actor_can_unlimited =
                actor_is_admin || actor.has_permission("requests.unlimited");
            let can_reveal_code = roles_by_id.get(&row.role_id).is_some_and(|role| {
                let rperms = perms_by_role
                    .get(&role.id)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                actor_can_grant_role(actor_is_admin, &actor.permissions, role, rperms)
            }) && (!grants_auto_approve || actor_can_auto)
                && (!grants_unlimited || actor_can_unlimited);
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
                role_name: roles_by_id
                    .get(&row.role_id)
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

        // Plex-targeted invites are always personal single-use invites.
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
        let actor_is_admin = actor.is_effective_admin();
        if !actor_is_admin {
            let actor_can_auto = actor.has_permission("requests.auto_approve")
                || (actor.has_permission("requests.manage")
                    && actor.has_permission("library.manage"));
            if input.profile_overrides.iter().any(|ov| {
                ov.effect == marquee_domain::PermissionEffect::Grant
                    && ov.auto_approve == Some(true)
            }) && !actor_can_auto
            {
                return Err(CoreError::Forbidden(
                    "Cannot create an invite granting auto-approve without 'requests.auto_approve' permission"
                        .into(),
                ));
            }
            if (input.quota_override.movie_limit == Some(0)
                || input.quota_override.tv_limit == Some(0))
                && !actor.has_permission("requests.unlimited")
            {
                return Err(CoreError::Forbidden(
                    "Cannot create an invite granting unlimited quota without 'requests.unlimited' permission"
                        .into(),
                ));
            }
        }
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

                    // Anti-escalation: non-Admin actors cannot invite to Admin or any role
                    // containing permissions they do not themselves hold.
                    if !actor_is_admin {
                        if target_role.is_system {
                            return Err(CoreError::Forbidden(
                                "Only Admins can create invites for the Admin role".into(),
                            ));
                        }
                        let role_perms = role_permissions::Entity::find()
                            .filter(role_permissions::Column::RoleId.eq(target_role.id))
                            .all(tx)
                            .await?;
                        for rp in role_perms {
                            if !actor_perms.contains(&rp.permission) {
                                return Err(CoreError::Forbidden(format!(
                                    "Cannot create an invite granting permission '{}' that you do not hold",
                                    rp.permission
                                )));
                            }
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
                        Some(&updated.id.to_string()),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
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
    /// Non-Admin actors cannot revoke invites targeting roles with higher privileges than their own.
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
        let actor_is_admin = actor.is_effective_admin();
        let actor_perms = actor.permissions.clone();
        let actor_uid = actor.user_id.to_string();
        self.db
            .write_tx(|tx| {
                let actor_perms = actor_perms.clone();
                let actor_uid = actor_uid.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    let Some(row) = user_invites::Entity::find_by_id(invite_id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Invite {} not found",
                            invite_id.as_i64()
                        )));
                    };

                    if !actor_is_admin {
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
                        let allowed = target_role.as_ref().is_some_and(|r| {
                            actor_can_grant_role(false, &actor_perms, r, &role_perms)
                        });
                        if !allowed {
                            return Err(CoreError::Forbidden(
                                "Cannot revoke an invite for a role with higher privileges than your own"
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
                        Some(&invite_id.as_i64().to_string()),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        None,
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
        let allow_local = row.allow_local && auth_cfg.local_auth_enabled;
        let allow_plex = row.allow_plex && auth_cfg.plex.enabled;
        let plex_target = load_invite_plex_target(conn, row.id).await?;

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

    /// Redeems an invite by creating a local username + password account and issuing a session.
    pub async fn accept_local_invite(
        &self,
        raw_code: &str,
        input: AcceptLocalInviteInput,
        audit: AuditContext,
    ) -> Result<(AuthPrincipal, String), CoreError> {
        let auth_cfg = self.settings.get_auth().await?.settings;
        if !auth_cfg.local_auth_enabled {
            return Err(CoreError::Forbidden(
                "Local password authentication is disabled".into(),
            ));
        }
        let code = raw_code.trim();
        if code.is_empty() || code.len() > 128 {
            return Err(CoreError::NotFound("Invite not found".into()));
        }
        let username = input.username.trim().to_string();
        if username.chars().count() < MIN_USERNAME_CHARS
            || username.chars().count() > MAX_USERNAME_CHARS
            || username.chars().any(char::is_control)
        {
            return Err(CoreError::validation(
                format!(
                    "Username must be {MIN_USERNAME_CHARS}-{MAX_USERNAME_CHARS} characters without control characters"
                ),
                Some("username"),
            ));
        }
        if input.password.chars().count() < MIN_PASSWORD_CHARS {
            return Err(CoreError::validation(
                format!("Password must be at least {MIN_PASSWORD_CHARS} characters"),
                Some("password"),
            ));
        }
        if input.password.len() > MAX_PASSWORD_BYTES {
            return Err(CoreError::validation(
                format!("Password must not exceed {MAX_PASSWORD_BYTES} bytes"),
                Some("password"),
            ));
        }
        let email = normalize_and_validate_email(input.email.as_deref(), "email")?;

        // Fast ReadDb pre-check before spending Argon2id CPU cycles.
        let hash = sha256_hex(code);
        let pre = user_invites::Entity::find()
            .filter(user_invites::Column::CodeHash.eq(&hash))
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound("Invite not found".into()))?;
        ensure_invite_usable(&pre, true, false)?;

        // Hash password outside any DB write transaction.
        let pw_plain = input.password;
        let pw_hash = tokio::task::spawn_blocking(move || hash_password(&pw_plain))
            .await
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Password hashing join error: {e}")))?
            .map_err(CoreError::Internal)?;

        let new_uid = self
            .db
            .write_tx(|tx| {
                let hash = hash.clone();
                let username = username.clone();
                let email = email.clone();
                let pw_hash = pw_hash.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    let invite = consume_invite_slot_tx(tx, &hash, true, false).await?;
                    let plex_target = load_invite_plex_target(tx, invite.id).await?;
                    if let Some(ref target) = plex_target
                        && user_identities::Entity::find()
                            .filter(user_identities::Column::Provider.eq("plex"))
                            .filter(user_identities::Column::ProviderSubject.eq(&target.plex_id))
                            .one(tx)
                            .await?
                            .is_some()
                    {
                        return Err(CoreError::Conflict(
                            "This Plex account already has a Marquee account. Please sign in normally."
                                .into(),
                        ));
                    }

                    let now = Utc::now().fixed_offset();
                    let new_uid = UserId::new_v7();
                    let uid_str = new_uid.to_string();

                    users::ActiveModel {
                        id: Set(uid_str.clone()),
                        username: Set(username.clone()),
                        email: Set(email.clone()),
                        password_hash: Set(Some(pw_hash)),
                        disabled: Set(false),
                        preferences_json: Set("{}".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict("Username or email is already taken".into())
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    if let Some(ref target) = plex_target {
                        let meta_username = target
                            .username
                            .as_deref()
                            .unwrap_or(&username);
                        let meta_email = target.email.as_deref().or(email.as_deref());
                        let meta_json = build_identity_metadata_json(meta_username, meta_email);
                        user_identities::ActiveModel {
                            user_id: Set(uid_str.clone()),
                            provider: Set("plex".to_string()),
                            provider_subject: Set(target.plex_id.clone()),
                            metadata_json: Set(meta_json),
                            access_token_enc: Set(None),
                            created_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await
                        .map_err(|e| {
                            if is_unique_violation(&e) {
                                CoreError::Conflict(
                                    "This Plex account already has a Marquee account".into(),
                                )
                            } else {
                                CoreError::from(e)
                            }
                        })?;
                    }

                    apply_invite_role_and_policies_tx(tx, &uid_str, &invite, now).await?;

                    record_audit_tx(
                        tx,
                        Some(&uid_str),
                        "invites.accepted_local",
                        Some(&invite.id.to_string()),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({ "username": username })),
                    )
                    .await?;

                    Ok::<UserId, CoreError>(new_uid)
                })
            })
            .await?;

        let lifetime_days = self
            .settings
            .get_auth()
            .await
            .map(|a| a.settings.session_lifetime_days)
            .unwrap_or(30);
        self.auth
            .issue_session_for_user(
                new_uid,
                "local",
                audit.ip_address,
                audit.user_agent,
                Some(lifetime_days),
            )
            .await
    }

    /// Starts a Plex OAuth PIN flow bound strictly to a valid shareable invite code.
    pub async fn plex_invite_start(&self, raw_code: &str) -> Result<PlexLoginPinResponse, CoreError> {
        let code = raw_code.trim();
        if code.is_empty() || code.len() > 128 {
            return Err(CoreError::NotFound("Invite not found".into()));
        }
        let auth_cfg = self.settings.get_auth().await?.settings;
        if !auth_cfg.plex.enabled {
            return Err(CoreError::Forbidden(
                "Plex authentication is disabled".into(),
            ));
        }
        let hash = sha256_hex(code);
        let row = user_invites::Entity::find()
            .filter(user_invites::Column::CodeHash.eq(&hash))
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound("Invite not found".into()))?;
        ensure_invite_usable(&row, false, true)?;

        let base = self.plex_api_base.clone();
        reject_cloud_metadata_url(&base).map_err(|e| CoreError::External(e.to_string()))?;

        let client_identifier = self.external_auth.instance_client_id().await?;
        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await
            .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;

        let url = format!("{base}/api/v2/pins?strong=true");
        let res = with_plex_headers(client.post(&url), &client_identifier, None)
            .send()
            .await
            .map_err(|e| {
                CoreError::External(format!("Plex PIN request failed: {}", e.without_url()))
            })?;
        if !res.status().is_success() {
            return Err(CoreError::External(format!(
                "Plex PIN creation failed (HTTP {})",
                res.status()
            )));
        }
        let pin: PlexPinResponseBody = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| CoreError::External(format!("Invalid Plex PIN JSON: {e}")))?;

        self.plex_invite_pins
            .insert(
                pin.id,
                PendingPlexInvitePin {
                    invite_code_hash: hash,
                    code: pin.code.clone(),
                    client_identifier: client_identifier.clone(),
                    api_base_url: base,
                },
            )
            .await;

        let mut qs = url::form_urlencoded::Serializer::new(String::new());
        qs.append_pair("clientID", &client_identifier)
            .append_pair("code", &pin.code)
            .append_pair("context[device][product]", "Marquee");
        let auth_url = format!("https://app.plex.tv/auth#?{}", qs.finish());

        Ok(PlexLoginPinResponse {
            pin_id: pin.id,
            code: pin.code,
            auth_url,
        })
    }

    /// Polls a pending Plex invite PIN, creates the user with the invite's role/profiles/quotas,
    /// stores their encrypted `X-Plex-Token` for Watchlist sync, and issues a session.
    pub async fn plex_invite_poll(
        &self,
        raw_code: &str,
        pin_id: i64,
        audit: AuditContext,
    ) -> Result<(PlexLoginPollResponse, Option<String>), CoreError> {
        let code = raw_code.trim();
        if code.is_empty() || code.len() > 128 {
            return Err(CoreError::NotFound("Invite not found".into()));
        }
        let auth_cfg = self.settings.get_auth().await?.settings;
        if !auth_cfg.plex.enabled {
            return Err(CoreError::Forbidden(
                "Plex authentication is disabled".into(),
            ));
        }
        let hash = sha256_hex(code);
        let Some(pending) = self.plex_invite_pins.get(&pin_id).await else {
            return Err(CoreError::Unauthorized(
                "Plex invite PIN is unknown or expired".into(),
            ));
        };
        if pending.invite_code_hash != hash {
            return Err(CoreError::Forbidden(
                "Plex PIN does not match this invite".into(),
            ));
        }

        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await
            .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;

        let pin_url = format!("{}/api/v2/pins/{pin_id}", pending.api_base_url);
        let res = with_plex_headers(
            client
                .get(&pin_url)
                .query(&[("code", pending.code.as_str())]),
            &pending.client_identifier,
            None,
        )
        .send()
        .await
        .map_err(|e| CoreError::External(format!("Plex PIN poll failed: {}", e.without_url())))?;
        if !res.status().is_success() {
            return Err(CoreError::External(format!(
                "Plex PIN poll returned HTTP {}",
                res.status()
            )));
        }
        let poll: PlexPinPollBody = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| CoreError::External(format!("Invalid Plex PIN poll JSON: {e}")))?;

        let Some(auth_token) = non_empty_trimmed(poll.auth_token.as_deref()).map(str::to_string)
        else {
            return Ok((
                PlexLoginPollResponse {
                    authorized: false,
                    principal: None,
                },
                None,
            ));
        };

        if self.plex_invite_pins.remove(&pin_id).await.is_none() {
            return Err(CoreError::Unauthorized(
                "Plex invite PIN has already been consumed or expired".into(),
            ));
        }

        let user_url = format!("{}/api/v2/user", pending.api_base_url);
        let ures = with_plex_headers(
            client.get(&user_url),
            &pending.client_identifier,
            Some(&auth_token),
        )
        .send()
        .await
        .map_err(|e| {
            CoreError::External(format!("Plex user lookup failed: {}", e.without_url()))
        })?;
        if !ures.status().is_success() {
            return Err(CoreError::Unauthorized(format!(
                "Plex user endpoint returned HTTP {}",
                ures.status()
            )));
        }
        let plex_user: PlexUser = read_limited_json(ures, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| CoreError::External(format!("Invalid Plex user JSON: {e}")))?;

        let subject = plex_user.id.to_string();
        let username_hint = non_empty_trimmed(plex_user.username.as_deref())
            .or_else(|| non_empty_trimmed(plex_user.title.as_deref()))
            .map(str::to_string)
            .unwrap_or_else(|| format!("plex_{}", plex_user.id));
        let email = normalize_and_validate_email(plex_user.email.as_deref(), "email")?;
        let secret_key = self.secret_key.clone();

        let new_uid = self
            .db
            .write_tx(|tx| {
                let hash = hash.clone();
                let subject = subject.clone();
                let username_hint = username_hint.clone();
                let email = email.clone();
                let auth_token = auth_token.clone();
                let secret_key = secret_key.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    if user_identities::Entity::find()
                        .filter(user_identities::Column::Provider.eq("plex"))
                        .filter(user_identities::Column::ProviderSubject.eq(&subject))
                        .one(tx)
                        .await?
                        .is_some()
                    {
                        return Err(CoreError::Conflict(
                            "This Plex account already has a Marquee account. Please sign in normally."
                                .into(),
                        ));
                    }

                    let invite = consume_invite_slot_tx(tx, &hash, false, true).await?;
                    if let Some(target) = load_invite_plex_target(tx, invite.id).await?
                        && target.plex_id != subject
                    {
                        return Err(CoreError::Forbidden(
                            "This invite link is reserved for a different Plex account.".into(),
                        ));
                    }
                    let candidate = allocate_unique_username(tx, &username_hint, "plex").await?;
                    let new_uid = UserId::new_v7();
                    let uid_str = new_uid.to_string();
                    let now = Utc::now().fixed_offset();

                    users::ActiveModel {
                        id: Set(uid_str.clone()),
                        username: Set(candidate.clone()),
                        email: Set(email.clone()),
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

                    let meta_json = build_identity_metadata_json(&username_hint, email.as_deref());
                    let ident = user_identities::ActiveModel {
                        user_id: Set(uid_str.clone()),
                        provider: Set("plex".to_string()),
                        provider_subject: Set(subject.clone()),
                        metadata_json: Set(meta_json),
                        access_token_enc: Set(None),
                        token_updated_at: Set(None),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    let aad = plex_identity_token_aad(ident.id);
                    let enc = secret_key
                        .encrypt_with_aad(&auth_token, aad.as_bytes())
                        .map_err(CoreError::Internal)?;
                    let mut active_ident: user_identities::ActiveModel = ident.into();
                    active_ident.access_token_enc = Set(Some(enc));
                    active_ident.token_updated_at = Set(Some(now));
                    active_ident.update(tx).await?;

                    apply_invite_role_and_policies_tx(tx, &uid_str, &invite, now).await?;

                    record_audit_tx(
                        tx,
                        Some(&uid_str),
                        "invites.accepted_plex",
                        Some(&invite.id.to_string()),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "username": candidate,
                            "plex_subject": subject,
                        })),
                    )
                    .await?;

                    Ok::<UserId, CoreError>(new_uid)
                })
            })
            .await?;

        let lifetime_days = self
            .settings
            .get_auth()
            .await
            .map(|a| a.settings.session_lifetime_days)
            .unwrap_or(30);
        let (principal, session_token) = self
            .auth
            .issue_session_for_user(
                new_uid,
                "plex",
                audit.ip_address,
                audit.user_agent,
                Some(lifetime_days),
            )
            .await?;

        Ok((
            PlexLoginPollResponse {
                authorized: true,
                principal: Some(principal),
            },
            Some(session_token),
        ))
    }
}

fn ensure_invite_usable(
    row: &user_invites::Model,
    require_local: bool,
    require_plex: bool,
) -> Result<(), CoreError> {
    match compute_invite_status(row, Utc::now()) {
        InviteStatus::Active => {}
        InviteStatus::Revoked => {
            return Err(CoreError::Conflict("This invite link has been revoked".into()));
        }
        InviteStatus::Expired => {
            return Err(CoreError::Conflict("This invite link has expired".into()));
        }
        InviteStatus::UsedUp => {
            return Err(CoreError::Conflict(
                "This invite link has reached its maximum number of uses".into(),
            ));
        }
    }
    if require_local && !row.allow_local {
        return Err(CoreError::Forbidden(
            "This invite requires signing up with Plex".into(),
        ));
    }
    if require_plex && !row.allow_plex {
        return Err(CoreError::Forbidden(
            "This invite only allows local username & password sign-up".into(),
        ));
    }
    Ok(())
}

async fn consume_invite_slot_tx(
    tx: &DatabaseTransaction,
    code_hash: &str,
    require_local: bool,
    require_plex: bool,
) -> Result<user_invites::Model, CoreError> {
    let invite = user_invites::Entity::find()
        .filter(user_invites::Column::CodeHash.eq(code_hash))
        .one(tx)
        .await?
        .ok_or_else(|| CoreError::NotFound("Invite not found".into()))?;
    ensure_invite_usable(&invite, require_local, require_plex)?;

    use sea_orm::ExprTrait as _;
    let now = Utc::now().fixed_offset();
    let mut upd = user_invites::Entity::update_many()
        .col_expr(
            user_invites::Column::UsesCount,
            Expr::col(user_invites::Column::UsesCount).add(1),
        )
        .col_expr(user_invites::Column::UpdatedAt, Expr::value(now))
        .filter(user_invites::Column::Id.eq(invite.id))
        .filter(user_invites::Column::RevokedAt.is_null());
    if let Some(max_u) = invite.max_uses {
        upd = upd.filter(user_invites::Column::UsesCount.lt(max_u));
    }
    let res = upd.exec(tx).await?;
    if res.rows_affected == 0 {
        return Err(CoreError::Conflict(
            "This invite link is no longer available".into(),
        ));
    }
    Ok(invite)
}

async fn apply_invite_role_and_policies_tx(
    tx: &DatabaseTransaction,
    uid_str: &str,
    invite: &user_invites::Model,
    now: chrono::DateTime<chrono::FixedOffset>,
) -> Result<(), CoreError> {
    user_roles::ActiveModel {
        user_id: Set(uid_str.to_string()),
        role_id: Set(invite.role_id),
        source: Set("invite".to_string()),
    }
    .insert(tx)
    .await?;

    let overrides: Vec<UserProfileGrantOverrideSpec> =
        serde_json::from_str(&invite.profile_overrides_json).unwrap_or_default();
    if !overrides.is_empty() {
        let valid_profile_ids: HashSet<i64> = quality_profiles::Entity::find()
            .all(tx)
            .await?
            .into_iter()
            .map(|p| p.id)
            .collect();
        for ov in overrides {
            if !valid_profile_ids.contains(&ov.quality_profile_id.as_i64()) {
                continue;
            }
            let effect = match ov.effect {
                PermissionEffect::Grant => "grant",
                PermissionEffect::Deny => "deny",
            };
            user_request_profile_grants::ActiveModel {
                user_id: Set(uid_str.to_string()),
                media_type: Set(ov.media_type.as_str().to_string()),
                quality_profile_id: Set(ov.quality_profile_id.as_i64()),
                effect: Set(effect.to_string()),
                auto_approve: Set(ov.auto_approve),
                created_at: Set(now),
                updated_at: Set(now),
                ..Default::default()
            }
            .insert(tx)
            .await?;
        }
    }

    let quota: QuotaOverrideSpec =
        serde_json::from_str(&invite.quota_override_json).unwrap_or_default();
    if quota != QuotaOverrideSpec::default()
        || invite.plex_auto_request_movies
        || invite.plex_auto_request_tv
    {
        user_request_quotas::ActiveModel {
            user_id: Set(uid_str.to_string()),
            movie_limit: Set(quota.movie_limit),
            movie_window_days: Set(quota.movie_window_days),
            tv_limit: Set(quota.tv_limit),
            tv_window_days: Set(quota.tv_window_days),
            plex_auto_request_movies: Set(invite.plex_auto_request_movies),
            plex_auto_request_tv: Set(invite.plex_auto_request_tv),
            updated_at: Set(now),
        }
        .insert(tx)
        .await?;
    }

    Ok(())
}
