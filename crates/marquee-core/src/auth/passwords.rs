//! Password change, session-rotating password updates, and CLI Admin password recovery.
//!
//! Owns `change_password`, `change_password_and_rotate`, `change_password_internal`, and
//! `recover_admin_password`. Does *not* own initial setup or login (`auth::local_login`).
//! Invariants: Argon2id runs outside DB write TXs; deletes other sessions via O(1) `UserId`
//! predicates; uses `SessionStore::invalidate_and_insert` / `invalidate_batch` (zero hand-rolled
//! epoch math); CLI recovery locks `roles(Admin)` -> `settings(CONFIG_KEY_AUTH)` -> `users`.

use chrono::Utc;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};

use marquee_db::PgLockExt;
use marquee_db::entities::{api_keys, roles, sessions, settings, user_roles, users};
use marquee_domain::{SessionId, UserId, permissions::ROLE_ADMIN};

use crate::crypto::{generate_opaque_token, sha256_hex};
use crate::error::CoreError;
use crate::settings::CONFIG_KEY_AUTH;

use super::audit::truncate_user_agent;
use super::local_login::{SESSION_LIFETIME_DAYS, find_user_by_username_ci, non_empty_password_hash};
use super::{
    AuditContext, AuthService, CachedSession, load_auth_login_policy_tx, load_principal_conn,
    record_audit_tx,
};

impl AuthService {
    pub async fn change_password(
        &self,
        user_id: UserId,
        current_password: Option<&str>,
        new_password: &str,
        keep_session_token: Option<&str>,
        audit: AuditContext,
    ) -> Result<(), CoreError> {
        let _ = self
            .change_password_internal(
                user_id,
                current_password,
                new_password,
                keep_session_token,
                false,
                None,
                audit,
            )
            .await?;
        Ok(())
    }

    /// Changes a user's password, revokes all other sessions, and (when `current_session_token`
    /// is supplied) rotates the caller's session token so any previously stolen cookie is also
    /// invalidated.
    pub async fn change_password_and_rotate(
        &self,
        user_id: UserId,
        current_password: Option<&str>,
        new_password: &str,
        current_session_token: Option<&str>,
        lifetime_days: Option<i64>,
        audit: AuditContext,
    ) -> Result<Option<String>, CoreError> {
        self.change_password_internal(
            user_id,
            current_password,
            new_password,
            current_session_token,
            true,
            lifetime_days,
            audit,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn change_password_internal(
        &self,
        user_id: UserId,
        current_password: Option<&str>,
        new_password: &str,
        keep_session_token: Option<&str>,
        rotate_current_session: bool,
        lifetime_days: Option<i64>,
        audit: AuditContext,
    ) -> Result<Option<String>, CoreError> {
        let uid_str = user_id.to_string();
        let existing = users::Entity::find_by_id(&uid_str)
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound("User not found".to_string()))?;

        if existing.disabled {
            return Err(CoreError::Forbidden("Account is disabled".to_string()));
        }

        let env_proxy = self.env_trusted_proxies_configured();
        if let Some(existing_hash) = non_empty_password_hash(existing.password_hash.as_deref()) {
            let cur = current_password.unwrap_or("");
            if cur.is_empty() || !self.verify_password_offloaded(cur, existing_hash).await? {
                let _ = self
                    .record_audit(
                        Some(user_id),
                        "auth.password_change_failed",
                        Some("local"),
                        audit,
                        None,
                    )
                    .await;
                return Err(CoreError::Unauthorized(
                    "Current password is incorrect".to_string(),
                ));
            }
        } else {
            let policy = load_auth_login_policy_tx(self.db.read().conn(), env_proxy).await?;
            if !policy.local_auth_enabled {
                return Err(CoreError::Forbidden(
                    "Local password authentication is disabled".to_string(),
                ));
            }
        }

        let verified_hash = existing.password_hash.clone();
        let new_hash = self.hash_password_for_user(new_password).await?;
        let keep_hash = keep_session_token
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(sha256_hex);
        let rotated_raw = if rotate_current_session && keep_hash.is_some() {
            Some(generate_opaque_token())
        } else {
            None
        };
        let rotated_hash = rotated_raw.as_deref().map(sha256_hex);
        let now = Utc::now();
        let now_fixed = now.fixed_offset();
        let new_expires = (now
            + chrono::Duration::days(lifetime_days.unwrap_or(SESSION_LIFETIME_DAYS).clamp(1, 365)))
        .fixed_offset();
        let ua_capped = audit.user_agent.map(|s| truncate_user_agent(&s));
        let before_epoch = self.sessions.epoch();

        let (revoked_hashes, rotated_cache_entry) = self
            .db
            .write_tx_retry(|tx| {
                let uid_str = uid_str.clone();
                let verified_hash = verified_hash.clone();
                let new_hash = new_hash.clone();
                let keep_hash = keep_hash.clone();
                let rotated_hash = rotated_hash.clone();
                let ip = audit.ip_address.clone();
                let ua = ua_capped.clone();
                Box::pin(async move {
                    let row = users::Entity::find_by_id(&uid_str)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound("User not found".to_string()))?;
                    if row.disabled {
                        return Err(CoreError::Forbidden("Account is disabled".to_string()));
                    }
                    if row.password_hash != verified_hash {
                        return Err(CoreError::Unauthorized(
                            "Password changed concurrently; please retry".to_string(),
                        ));
                    }
                    if non_empty_password_hash(row.password_hash.as_deref()).is_none() {
                        let policy = load_auth_login_policy_tx(tx, env_proxy).await?;
                        if !policy.local_auth_enabled {
                            return Err(CoreError::Forbidden(
                                "Local password authentication is disabled".to_string(),
                            ));
                        }
                    }

                    let mut am: users::ActiveModel = row.into();
                    am.password_hash = Set(Some(new_hash));
                    am.updated_at = Set(now_fixed);
                    let saved_user = am.update(tx).await?;

                    let all_sessions = sessions::Entity::find()
                        .filter(sessions::Column::UserId.eq(&uid_str))
                        .all(tx)
                        .await?;

                    let mut revoke_hashes = Vec::new();
                    let mut kept_live = false;
                    let mut current_meta: Option<(Option<String>, Option<String>)> = None;
                    for sess in all_sessions {
                        let is_kept = keep_hash.as_deref() == Some(sess.token_hash.as_str());
                        let is_live = sess.expires_at > now_fixed;
                        if is_kept && is_live && !rotate_current_session {
                            kept_live = true;
                            continue;
                        }
                        if is_kept && is_live && sess.client_kind == "web" {
                            current_meta =
                                Some((sess.auth_provider.clone(), sess.auth_subject.clone()));
                        }
                        revoke_hashes.push(sess.token_hash);
                    }

                    // O(1) bind-parameter delete instead of `Id.is_in(unbounded_vec)`.
                    let mut del = sessions::Entity::delete_many()
                        .filter(sessions::Column::UserId.eq(&uid_str));
                    if !rotate_current_session
                        && kept_live
                        && let Some(ref kh) = keep_hash
                    {
                        del = del.filter(sessions::Column::TokenHash.ne(kh));
                    }
                    del.exec(tx).await?;

                    let rotated_entry = if let Some(ref rh) = rotated_hash {
                        let Some((auth_provider, auth_subject)) = current_meta else {
                            return Err(CoreError::Unauthorized(
                                "Current session is no longer valid; please sign in again"
                                    .to_string(),
                            ));
                        };
                        sessions::ActiveModel {
                            id: Set(SessionId::new_v4().to_string()),
                            user_id: Set(uid_str.clone()),
                            token_hash: Set(rh.clone()),
                            user_agent: Set(ua.clone()),
                            ip_address: Set(ip.clone()),
                            auth_provider: Set(auth_provider.clone()),
                            auth_subject: Set(auth_subject.clone()),
                            expires_at: Set(new_expires),
                            created_at: Set(now_fixed),
                            client_kind: Set("web".to_string()),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                        let mut principal = load_principal_conn(tx, &saved_user).await?;
                        principal.session_token_hash = Some(rh.clone());
                        principal.session_provider = auth_provider;
                        principal.session_subject = auth_subject;
                        Some((rh.clone(), principal))
                    } else {
                        None
                    };

                    record_audit_tx(
                        tx,
                        Some(&uid_str),
                        "auth.password_changed",
                        Some("local"),
                        ip.as_deref(),
                        ua.as_deref(),
                        None,
                    )
                    .await?;

                    Ok::<_, CoreError>((revoke_hashes, rotated_entry))
                })
            })
            .await?;

        if let Some((rh, mut principal)) = rotated_cache_entry {
            let exp_utc = new_expires.with_timezone(&Utc);
            principal.credential_expires_at = Some(exp_utc);
            self.sessions
                .invalidate_and_insert(
                    &revoked_hashes,
                    rh,
                    CachedSession {
                        session_id: None,
                        principal,
                        expires_at: exp_utc,
                    },
                    before_epoch,
                )
                .await;
        } else {
            self.sessions.invalidate_batch(&revoked_hashes, &[]).await;
        }
        Ok(rotated_raw)
    }

    /// CLI / out-of-band password recovery for an Admin account.
    /// Verifies the target user holds the `Admin` role, resets their password, re-enables the
    /// account, re-enables `local_auth_enabled` if it had been disabled, revokes all active
    /// sessions and API keys, and writes a security audit event.
    pub async fn recover_admin_password(
        &self,
        username: &str,
        new_password: &str,
    ) -> Result<UserId, CoreError> {
        let pw_hash = self.hash_password_for_user(new_password).await?;
        let uname = username.trim().to_string();
        if uname.is_empty() {
            return Err(CoreError::validation(
                "Username is required",
                Some("username"),
            ));
        }
        let now = Utc::now().fixed_offset();

        let (uid, reenabled_local_auth) = self
            .db
            .write_tx_retry(|tx| {
                let uname = uname.clone();
                let pw_hash = pw_hash.clone();
                Box::pin(async move {
                    // Canonical PG lock order: roles(Admin) -> settings(CONFIG_KEY_AUTH) -> users.
                    let admin_role = roles::Entity::find()
                        .filter(roles::Column::Name.eq(ROLE_ADMIN))
                        .filter(roles::Column::IsSystem.eq(true))
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?;
                    let auth_row = settings::Entity::find_by_id(CONFIG_KEY_AUTH)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?;

                    let user_lookup = find_user_by_username_ci(tx, &uname)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("User '{uname}' not found")))?;
                    let user = users::Entity::find_by_id(&user_lookup.id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("User '{uname}' not found")))?;
                    let uid: UserId = user.id.parse().map_err(|e| {
                        CoreError::Internal(anyhow::anyhow!("Invalid user UUID: {e}"))
                    })?;

                    let is_admin = match admin_role {
                        Some(role) => user_roles::Entity::find()
                            .filter(user_roles::Column::UserId.eq(&user.id))
                            .filter(user_roles::Column::RoleId.eq(role.id))
                            .one(tx)
                            .await?
                            .is_some(),
                        None => false,
                    };
                    if !is_admin {
                        return Err(CoreError::Forbidden(format!(
                            "User '{uname}' does not hold the {ROLE_ADMIN} role"
                        )));
                    }

                    let canonical_username = user.username.clone();
                    let mut am: users::ActiveModel = user.into();
                    am.password_hash = Set(Some(pw_hash));
                    am.disabled = Set(false);
                    am.updated_at = Set(now);
                    am.update(tx).await?;

                    sessions::Entity::delete_many()
                        .filter(sessions::Column::UserId.eq(uid.to_string()))
                        .exec(tx)
                        .await?;
                    api_keys::Entity::delete_many()
                        .filter(api_keys::Column::UserId.eq(uid.to_string()))
                        .exec(tx)
                        .await?;
                    marquee_db::entities::user_calendar_tokens::Entity::delete_by_id(
                        uid.to_string(),
                    )
                    .exec(tx)
                    .await?;

                    let mut reenabled_local_auth = false;
                    if let Some(auth_row) = auth_row
                        && let Ok(mut parsed) =
                            serde_json::from_str::<serde_json::Value>(&auth_row.value_text)
                        && let Some(obj) = parsed.as_object_mut()
                        && obj.get("local_auth_enabled").and_then(|v| v.as_bool()) == Some(false)
                    {
                        obj.insert(
                            "local_auth_enabled".to_string(),
                            serde_json::Value::Bool(true),
                        );
                        let encoded = serde_json::to_string(&parsed)
                            .map_err(|e| CoreError::Internal(e.into()))?;
                        let mut auth_am: settings::ActiveModel = auth_row.into();
                        auth_am.value_text = Set(encoded);
                        auth_am.updated_at = Set(now);
                        auth_am.update(tx).await?;
                        reenabled_local_auth = true;
                    }

                    record_audit_tx(
                        tx,
                        Some(&uid.to_string()),
                        "auth.admin_recovery",
                        Some("cli"),
                        None,
                        None,
                        Some(serde_json::json!({
                            "username": canonical_username,
                            "reenabled_local_auth": reenabled_local_auth,
                        })),
                    )
                    .await?;
                    Ok::<(UserId, bool), CoreError>((uid, reenabled_local_auth))
                })
            })
            .await?;

        if reenabled_local_auth && let Some(ref config_store) = self.config_store {
            config_store.invalidate_key(CONFIG_KEY_AUTH).await;
        }
        self.sessions.invalidate_user(uid).await;
        Ok(uid)
    }
}
