use std::collections::HashSet;

use chrono::Utc;
use marquee_db::entities::{
    quality_profiles, user_identities, user_invites, user_request_profile_grants,
    user_request_quotas, user_roles, users,
};
use marquee_domain::{
    PermissionEffect, QuotaOverrideSpec, UserId, UserProfileGrantOverrideSpec,
};
use marquee_integrations::http::{
    DEFAULT_MAX_RESPONSE_BYTES, read_limited_json, redact_urls_in_text, reject_cloud_metadata_url,
};
use sea_orm::sea_query::Expr;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, Set};
use serde::Deserialize;
use serde_json::json;

use super::service::{
    MAX_USERNAME_CHARS, compute_invite_status, load_invite_plex_target, non_empty_trimmed,
};
use super::types::{AcceptLocalInviteInput, InviteStatus};
use super::{InviteService, PendingPlexInvitePin};
use crate::auth::{AuditContext, AuthPrincipal, normalize_and_validate_email, record_audit_tx};
use crate::crypto::{MAX_PASSWORD_BYTES, hash_password, sha256_hex};
use crate::error::{CoreError, is_unique_violation};
use crate::external_auth::identity::{allocate_unique_username, build_identity_metadata_json};
use crate::external_auth::{
    PlexLoginPinResponse, PlexLoginPollResponse, plex_identity_token_aad,
};

const MIN_USERNAME_CHARS: usize = 2;
const MIN_PASSWORD_CHARS: usize = 8;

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

impl InviteService {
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
                        let meta_username = target.username.as_deref().unwrap_or(&username);
                        let meta_email = target.email.as_deref().or(email.as_deref());
                        let meta_json = build_identity_metadata_json(meta_username, meta_email);
                        user_identities::ActiveModel {
                            user_id: Set(uid_str.clone()),
                            provider: Set("plex".to_string()),
                            provider_subject: Set(target.plex_id.clone()),
                            metadata_json: Set(meta_json),
                            access_token_enc: Set(None),
                            token_updated_at: Set(None),
                            created_at: Set(now),
                            updated_at: Set(now),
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

    let lock_key = format!("marquee:invite:{}", invite.id);
    marquee_db::acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;

    // Re-read after acquiring the advisory lock so concurrent redemptions/revocations serialize cleanly on PostgreSQL.
    let invite = user_invites::Entity::find_by_id(invite.id)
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
