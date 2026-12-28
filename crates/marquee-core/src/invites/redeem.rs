//! Invite redemption flows for local username/password signup and Plex OAuth PIN signup.
//!
//! Owns `accept_local_invite`, `plex_invite_start`, and `plex_invite_poll`, atomically consuming
//! invite slots and applying snapshotted roles, profile grants, and quotas. Does *not* own invite
//! admin CRUD (`invites::service`) or shared Plex HTTP PIN/user helpers (`external_auth::plex`).
//! Invariants: Argon2id password hashing and Plex HTTP calls run strictly outside DB write
//! transactions; PIN consumption is atomic via `moka` cache removal.

use std::collections::HashSet;

use chrono::Utc;
use marquee_db::entities::{quality_profiles, user_invites};
use marquee_domain::{QuotaOverrideSpec, UserId, UserProfileGrantOverrideSpec};
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QuerySelect};
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;

use super::preview::compute_invite_status;
use super::service::MAX_USERNAME_CHARS;
use super::types::{AcceptLocalInviteInput, InviteStatus};
use super::{InviteService, PendingPlexInvitePin, verify_inviter_authority_conn};
use crate::auth::{
    AuditContext, AuthPrincipal, load_auth_login_policy_tx, normalize_and_validate_email,
    record_audit_tx,
};
use crate::config_store::ConfigStore;
use crate::requests::{CONFIG_KEY_REQUESTS_SETTINGS, RequestSettings};
use crate::crypto::{generate_opaque_token, sha256_hex};
use crate::error::CoreError;
use crate::external_auth::identity::{allocate_unique_username, build_identity_metadata_json};
use crate::external_auth::plex::{
    create_plex_pin, fetch_plex_user, poll_plex_pin, verify_plex_server_access, verify_poll_nonce,
};
use crate::external_auth::{ExternalAuthService, PlexLoginPinResponse, PlexLoginPollResponse};
use crate::iam::{IamService, ProvisionUserSpec};
use crate::non_empty_trimmed;
use crate::requests::RequestService;
use crate::watchlist::WatchlistService;

const MIN_USERNAME_CHARS: usize = 2;

impl InviteService {
    /// Redeems an invite by creating a local username + password account and issuing a session.
    pub async fn accept_local_invite(
        &self,
        raw_code: &str,
        input: AcceptLocalInviteInput,
        audit: AuditContext,
    ) -> Result<(AuthPrincipal, String), CoreError> {
        self.accept_local_invite_with_prev(raw_code, input, audit, None)
            .await
    }

    /// Redeems an invite by creating a local account, revoking any prior browser session cookie.
    pub async fn accept_local_invite_with_prev(
        &self,
        raw_code: &str,
        input: AcceptLocalInviteInput,
        audit: AuditContext,
        previous_session_token: Option<&str>,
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
        let email = normalize_and_validate_email(input.email.as_deref(), "email")?;

        // Fast ReadDb pre-check before spending Argon2id CPU cycles.
        let hash = sha256_hex(code);
        let pre = user_invites::Entity::find()
            .filter(user_invites::Column::CodeHash.eq(&hash))
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound("Invite not found".into()))?;
        ensure_invite_usable(&pre, true, false)?;
        if pre.target_plex_id.is_some() {
            return Err(CoreError::Forbidden(
                "Plex-targeted invites must be redeemed by signing in with Plex".into(),
            ));
        }

        // Route password policy and Argon2id hashing through AuthService's bounded semaphore (IAM-09).
        let pw_hash = self
            .auth
            .hash_password_for_user(input.password.expose_secret())
            .await?;

        let config_store = self.settings.config_store();
        let new_uid = self
            .db
            .write_tx(|tx| {
                let hash = hash.clone();
                let username = username.clone();
                let email = email.clone();
                let pw_hash = pw_hash.clone();
                let audit = audit.clone();
                let config_store = config_store.clone();
                Box::pin(async move {
                    let policy = load_auth_login_policy_tx(tx, false).await?;
                    if !policy.local_auth_enabled {
                        return Err(CoreError::Forbidden(
                            "Local password authentication is disabled".into(),
                        ));
                    }
                    let invite = consume_invite_slot_tx(tx, &config_store, &hash, true, false).await?;
                    // Disallow local signup on Plex-targeted invites (F-14 / FED-07).
                    if invite.target_plex_id.is_some() {
                        return Err(CoreError::Forbidden(
                            "Plex-targeted invites must be redeemed by signing in with Plex".into(),
                        ));
                    }

                    let now = Utc::now().fixed_offset();
                    let new_uid = UserId::new_v7();
                    let uid_str = new_uid.to_string();

                    IamService::provision_user_tx(
                        tx,
                        ProvisionUserSpec {
                            id: new_uid,
                            username: username.clone(),
                            email: email.clone(),
                            password_hash: Some(pw_hash),
                            role_ids: vec![invite.role_id],
                            role_source: "invite",
                            disabled: false,
                        },
                    )
                    .await?;

                    apply_invite_policies_tx(tx, new_uid, &invite, now).await?;

                    record_audit_tx(
                        tx,
                        Some(&uid_str),
                        "invites.accepted_local",
                        Some("invite"),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({ "invite_id": invite.id, "username": username })),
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
            .issue_session_for_user_with_options(
                new_uid,
                "local",
                None,
                audit.ip_address,
                audit.user_agent,
                Some(lifetime_days),
                previous_session_token,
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
        let client_identifier = self.external_auth.instance_client_id().await?;
        let pin = create_plex_pin(&self.http, &base, &client_identifier).await?;
        let poll_nonce = generate_opaque_token();

        self.plex_invite_pins
            .insert(
                pin.id,
                PendingPlexInvitePin {
                    invite_code_hash: hash,
                    code: pin.code.clone(),
                    poll_nonce: SecretString::from(poll_nonce.clone()),
                    client_identifier,
                    api_base_url: base,
                },
            )
            .await;

        Ok(PlexLoginPinResponse {
            pin_id: pin.id,
            code: pin.code,
            auth_url: pin.auth_url,
            poll_nonce: Some(poll_nonce),
        })
    }

    /// Polls a pending Plex invite PIN, creates the user with the invite's role/profiles/quotas,
    /// stores their encrypted `X-Plex-Token` for Watchlist sync, and issues a session.
    pub async fn plex_invite_poll(
        &self,
        raw_code: &str,
        pin_id: i64,
        poll_nonce: &str,
        audit: AuditContext,
    ) -> Result<(PlexLoginPollResponse, Option<String>), CoreError> {
        self.plex_invite_poll_with_prev(raw_code, pin_id, poll_nonce, audit, None)
            .await
    }

    /// Polls a pending Plex invite PIN, revoking any prior browser session cookie on issuance.
    pub async fn plex_invite_poll_with_prev(
        &self,
        raw_code: &str,
        pin_id: i64,
        poll_nonce: &str,
        audit: AuditContext,
        previous_session_token: Option<&str>,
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
        if !verify_poll_nonce(pending.poll_nonce.expose_secret(), poll_nonce) {
            return Err(CoreError::Unauthorized(
                "Missing or mismatched Plex PIN cookie".into(),
            ));
        }
        if pending.invite_code_hash != hash {
            return Err(CoreError::Forbidden(
                "Plex PIN does not match this invite".into(),
            ));
        }

        let Some(auth_token) = poll_plex_pin(
            &self.http,
            &pending.api_base_url,
            &pending.client_identifier,
            pin_id,
            &pending.code,
        )
        .await?
        else {
            return Ok((
                PlexLoginPollResponse {
                    authorized: false,
                    principal: None,
                },
                None,
            ));
        };

        // Enforce Plex server access allowlist and fetch Plex user BEFORE consuming the PIN so
        // transient Plex errors do not destroy an authorized user's pending PIN.
        if let Err((_, err)) = verify_plex_server_access(
            &self.http,
            &pending.api_base_url,
            &pending.client_identifier,
            auth_token.expose_secret(),
            auth_cfg.plex.require_server_access,
            &auth_cfg.plex.allowed_machine_ids,
        )
        .await
        {
            return Err(err);
        }

        let plex_user = fetch_plex_user(
            &self.http,
            &pending.api_base_url,
            &pending.client_identifier,
            auth_token.expose_secret(),
        )
        .await?;

        if self.plex_invite_pins.remove(&pin_id).await.is_none() {
            return Err(CoreError::Unauthorized(
                "Plex invite PIN has already been consumed or expired".into(),
            ));
        }

        let subject = plex_user.id.to_string();
        let username_hint = non_empty_trimmed(plex_user.username.as_deref())
            .or_else(|| non_empty_trimmed(plex_user.title.as_deref()))
            .map(str::to_string)
            .unwrap_or_else(|| format!("plex_{}", plex_user.id));
        let email = normalize_and_validate_email(plex_user.email.as_deref(), "email")?;
        let external_auth = self.external_auth.clone();
        let config_store = self.settings.config_store();

        let new_uid = self
            .db
            .write_tx(|tx| {
                let hash = hash.clone();
                let subject = subject.clone();
                let username_hint = username_hint.clone();
                let email = email.clone();
                let auth_token = auth_token.clone();
                let external_auth = external_auth.clone();
                let config_store = config_store.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    let policy = load_auth_login_policy_tx(tx, false).await?;
                    if !policy.plex_usable {
                        return Err(CoreError::Forbidden(
                            "Plex authentication is disabled".into(),
                        ));
                    }
                    if ExternalAuthService::has_login_identity_tx(tx, "plex", &subject).await? {
                        return Err(CoreError::Conflict(
                            "This Plex account already has a Marquee account. Please sign in normally."
                                .into(),
                        ));
                    }

                    let invite = consume_invite_slot_tx(tx, &config_store, &hash, false, true).await?;
                    if let Some(ref target_plex_id) = invite.target_plex_id
                        && target_plex_id != &subject
                    {
                        return Err(CoreError::Forbidden(
                            "This invite link is reserved for a different Plex account.".into(),
                        ));
                    }
                    let candidate = allocate_unique_username(tx, &username_hint, "plex").await?;
                    let new_uid = UserId::new_v7();
                    let uid_str = new_uid.to_string();
                    let now = Utc::now().fixed_offset();

                    IamService::provision_user_tx(
                        tx,
                        ProvisionUserSpec {
                            id: new_uid,
                            username: candidate.clone(),
                            email: email.clone(),
                            password_hash: None,
                            role_ids: vec![invite.role_id],
                            role_source: "invite",
                            disabled: false,
                        },
                    )
                    .await?;

                    let meta_json = build_identity_metadata_json(&username_hint, email.as_deref());
                    external_auth
                        .link_identity_with_token_tx(
                            tx,
                            new_uid,
                            "plex",
                            "",
                            &subject,
                            meta_json,
                            Some(auth_token.expose_secret()),
                        )
                        .await?;

                    apply_invite_policies_tx(tx, new_uid, &invite, now).await?;

                    record_audit_tx(
                        tx,
                        Some(&uid_str),
                        "invites.accepted_plex",
                        Some("invite"),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "invite_id": invite.id,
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
            .issue_session_for_user_with_options(
                new_uid,
                "plex",
                Some(subject),
                audit.ip_address,
                audit.user_agent,
                Some(lifetime_days),
                previous_session_token,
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
    config_store: &ConfigStore,
    code_hash: &str,
    require_local: bool,
    require_plex: bool,
) -> Result<user_invites::Model, CoreError> {
    let Some((invite_id, invite_role_id, peek_creator_id)) = user_invites::Entity::find()
        .select_only()
        .column(user_invites::Column::Id)
        .column(user_invites::Column::RoleId)
        .column(user_invites::Column::CreatedByUserId)
        .filter(user_invites::Column::CodeHash.eq(code_hash))
        .into_tuple::<(i64, i64, Option<String>)>()
        .one(tx)
        .await?
    else {
        return Err(CoreError::NotFound("Invite not found".into()));
    };

    // Canonical lock order matching delete_role / delete_user: roles -> users -> advisory -> user_invites.
    IamService::lock_role_row_tx(tx, invite_role_id).await?;
    if let Some(creator_uid) = peek_creator_id
        .as_deref()
        .and_then(|s| s.parse::<UserId>().ok())
    {
        IamService::lock_users_sorted_tx(tx, &[creator_uid]).await?;
    }
    let lock_key = format!("marquee:invite:{invite_id}");
    marquee_db::acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;

    // Re-read after acquiring the role + creator + advisory locks so concurrent redemptions,
    // role edits, and inviter revocations serialize cleanly.
    let invite = user_invites::Entity::find_by_id(invite_id)
        .one(tx)
        .await?
        .ok_or_else(|| CoreError::NotFound("Invite not found".into()))?;
    if invite.role_id != invite_role_id || invite.created_by_user_id != peek_creator_id {
        return Err(CoreError::Conflict(
            "Invite changed concurrently; please retry".into(),
        ));
    }
    ensure_invite_usable(&invite, require_local, require_plex)?;
    let req_settings: RequestSettings = config_store
        .get_json_tx(tx, CONFIG_KEY_REQUESTS_SETTINGS)
        .await?
        .unwrap_or_default();
    if !verify_inviter_authority_conn(tx, &req_settings, &invite).await? {
        return Err(CoreError::Conflict("This invite link is no longer valid".into()));
    }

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

async fn apply_invite_policies_tx(
    tx: &DatabaseTransaction,
    user_id: UserId,
    invite: &user_invites::Model,
    now: chrono::DateTime<chrono::FixedOffset>,
) -> Result<(), CoreError> {
    let raw_overrides: Vec<UserProfileGrantOverrideSpec> =
        serde_json::from_str(&invite.profile_overrides_json).unwrap_or_default();
    let valid_overrides = if raw_overrides.is_empty() {
        Vec::new()
    } else {
        let valid_profile_ids: HashSet<i64> = quality_profiles::Entity::find()
            .select_only()
            .column(quality_profiles::Column::Id)
            .into_tuple::<i64>()
            .all(tx)
            .await?
            .into_iter()
            .collect();
        raw_overrides
            .into_iter()
            .filter(|ov| valid_profile_ids.contains(&ov.quality_profile_id.as_i64()))
            .collect()
    };

    let quota: QuotaOverrideSpec =
        serde_json::from_str(&invite.quota_override_json).unwrap_or_default();

    if !valid_overrides.is_empty() || quota != QuotaOverrideSpec::default() {
        RequestService::apply_user_policy_tx(tx, user_id, &valid_overrides, quota, now).await?;
    }

    if invite.plex_auto_request_movies || invite.plex_auto_request_tv {
        WatchlistService::set_user_preferences_tx(
            tx,
            user_id,
            invite.plex_auto_request_movies,
            invite.plex_auto_request_tv,
        )
        .await?;
    }

    Ok(())
}
