//! Session authentication, live re-validation, expiry cleanup, and external session issuance.
//!
//! Owns `authenticate_session`, `is_principal_still_valid`, `revoke_sessions_by_provider`,
//! `cleanup_expired_sessions*`, and `issue_session_for_user*`.
//! Does *not* own local login/setup (`auth::local_login`) or password changes (`auth::passwords`).
//! Invariants: reads cache via `SessionStore::get_with_epoch`; fails closed on empty API key
//! scopes or demoted `is_effective_admin`; batches expired cleanup in 500-row chunks respecting
//! `CancellationToken`.

use std::collections::BTreeSet;

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder, QuerySelect,
    Set,
};
use tokio_util::sync::CancellationToken;

use marquee_db::PgLockExt;
use marquee_db::entities::{api_keys, device_pairing_codes, sessions, users};
use marquee_domain::{ApiKeyId, SessionId, UserId};

use crate::crypto::{generate_opaque_token, sha256_hex};
use crate::error::CoreError;

use super::audit::truncate_user_agent;
use super::local_login::SESSION_LIFETIME_DAYS;
use super::{AuthMethod, AuthPrincipal, AuthService, CachedSession, load_principal_conn, record_audit_tx};

const CLEANUP_BATCH_SIZE: u64 = 500;

impl AuthService {
    pub async fn authenticate_session(&self, raw_token: &str) -> Result<AuthPrincipal, CoreError> {
        let trimmed = raw_token.trim();
        if trimmed.is_empty()
            || trimmed.starts_with(super::DEVICE_ACCESS_TOKEN_PREFIX)
            || trimmed.starts_with(super::DEVICE_REFRESH_TOKEN_PREFIX)
        {
            return Err(CoreError::Unauthorized(
                "Invalid or expired session".to_string(),
            ));
        }
        let token_hash = sha256_hex(trimmed);
        let now = Utc::now();

        if self.sessions.is_token_hash_revoked(&token_hash).await {
            return Err(CoreError::Unauthorized(
                "Invalid or expired session".to_string(),
            ));
        }

        if let Some((cached, cache_epoch)) = self.sessions.get_with_epoch(&token_hash).await {
            if cached.expires_at > now {
                if cached.principal.auth_method != AuthMethod::Session {
                    return Err(CoreError::Unauthorized(
                        "Invalid or expired session".to_string(),
                    ));
                }
                let mut principal = cached.principal;
                principal.credential_expires_at = Some(cached.expires_at);
                principal.auth_epoch = cache_epoch;
                return Ok(principal);
            }
            self.sessions.invalidate(&token_hash).await;
        }

        let before_epoch = self.sessions.epoch();

        let Some(sess) = sessions::Entity::find()
            .filter(sessions::Column::TokenHash.eq(&token_hash))
            .one(self.db.read().conn())
            .await?
        else {
            return Err(CoreError::Unauthorized(
                "Invalid or expired session".to_string(),
            ));
        };

        if sess.client_kind != "web" {
            return Err(CoreError::Unauthorized(
                "Invalid or expired session".to_string(),
            ));
        }

        let expires_at = sess.expires_at.with_timezone(&Utc);
        if expires_at <= now {
            return Err(CoreError::Unauthorized("Session expired".to_string()));
        }

        let Some(user) = users::Entity::find_by_id(&sess.user_id)
            .one(self.db.read().conn())
            .await?
        else {
            return Err(CoreError::Unauthorized(
                "Session user not found".to_string(),
            ));
        };

        if user.disabled {
            return Err(CoreError::Forbidden("Account is disabled".to_string()));
        }

        let mut principal = load_principal_conn(self.db.read().conn(), &user).await?;
        principal.session_token_hash = Some(token_hash.clone());
        principal.session_provider = sess.auth_provider;
        principal.session_subject = sess.auth_subject;
        principal.credential_expires_at = Some(expires_at);
        principal.auth_epoch = before_epoch;

        self.sessions
            .insert_if_epoch(
                token_hash,
                CachedSession {
                    session_id: sess.id.parse().ok(),
                    principal: principal.clone(),
                    expires_at,
                },
                before_epoch,
            )
            .await;

        Ok(principal)
    }

    /// Re-verifies on `ReadDb` that an already-authenticated principal (session or API key)
    /// has not been revoked, expired, disabled, demoted from Admin, or had its permissions reduced.
    pub async fn is_principal_still_valid(
        &self,
        principal: &AuthPrincipal,
    ) -> Result<bool, CoreError> {
        let conn = self.db.read().conn();
        let now = Utc::now();
        let uid_str = principal.user_id.to_string();
        let Some(user) = users::Entity::find_by_id(&uid_str).one(conn).await? else {
            return Ok(false);
        };
        if user.disabled {
            return Ok(false);
        }
        let mut live = load_principal_conn(conn, &user).await?;

        match principal.auth_method {
            AuthMethod::Session | AuthMethod::DeviceSession => {
                live.auth_method = principal.auth_method;
                let Some(ref hash) = principal.session_token_hash else {
                    return Ok(false);
                };
                let Some(sess) = sessions::Entity::find()
                    .filter(sessions::Column::TokenHash.eq(hash))
                    .filter(sessions::Column::UserId.eq(&uid_str))
                    .one(conn)
                    .await?
                else {
                    return Ok(false);
                };
                if (principal.auth_method == AuthMethod::DeviceSession)
                    == (sess.client_kind == "web")
                {
                    return Ok(false);
                }
                if sess.expires_at.with_timezone(&Utc) <= now {
                    return Ok(false);
                }
            }
            AuthMethod::ApiKey { .. } => {
                let Some(key_id) = principal.api_key_id else {
                    return Ok(false);
                };
                let Some(key_row) = api_keys::Entity::find_by_id(key_id.as_i64())
                    .filter(api_keys::Column::UserId.eq(&uid_str))
                    .one(conn)
                    .await?
                else {
                    return Ok(false);
                };
                let live_exp = key_row.expires_at.map(|ts| ts.with_timezone(&Utc));
                if let Some(exp) = live_exp
                    && exp <= now
                {
                    return Ok(false);
                }
                if live_exp != principal.credential_expires_at {
                    return Ok(false);
                }
                if let Some(scopes_raw) = key_row.scopes_json.as_deref() {
                    let Ok(scopes) = serde_json::from_str::<Vec<String>>(scopes_raw) else {
                        return Ok(false);
                    };
                    if scopes.is_empty() {
                        return Ok(false);
                    }
                    live.auth_method = AuthMethod::ApiKey { scoped: true };
                    let allowed: BTreeSet<String> = scopes.into_iter().collect();
                    live.permissions.retain(|p| allowed.contains(p));
                } else {
                    live.auth_method = AuthMethod::ApiKey { scoped: false };
                }
            }
        }

        if principal.is_effective_admin() && !live.is_effective_admin() {
            return Ok(false);
        }

        Ok(principal
            .permissions
            .iter()
            .all(|p| live.permissions.contains(p)))
    }

    /// Revokes all persisted interactive sessions issued by `provider` (e.g. `"forward_auth"`)
    /// inside a write transaction and broadcasts a full cache/SSE invalidation.
    pub async fn revoke_sessions_by_provider(&self, provider: &str) -> Result<u64, CoreError> {
        let provider_owned = provider.trim().to_string();
        if provider_owned.is_empty() {
            return Ok(0);
        }
        let deleted = self
            .db
            .write_tx_retry(|tx| {
                let provider_owned = provider_owned.clone();
                Box::pin(async move {
                    let res = sessions::Entity::delete_many()
                        .filter(sessions::Column::AuthProvider.eq(provider_owned))
                        .exec(tx)
                        .await?;
                    Ok::<u64, CoreError>(res.rows_affected)
                })
            })
            .await?;
        self.sessions.invalidate_all().await;
        Ok(deleted)
    }

    /// Purges expired interactive sessions and expired personal API keys in 500-row batches.
    pub async fn cleanup_expired_sessions(&self) -> Result<u64, CoreError> {
        self.cleanup_expired_sessions_with_cancel(&CancellationToken::new())
            .await
    }

    pub async fn cleanup_expired_sessions_with_cancel(
        &self,
        cancel: &CancellationToken,
    ) -> Result<u64, CoreError> {
        let now = Utc::now().fixed_offset();
        let mut total_affected = 0u64;

        loop {
            if cancel.is_cancelled() {
                break;
            }
            let (deleted_count, hashes, raw_len) = self
                .db
                .write_tx_retry(|tx| {
                    Box::pin(async move {
                        let rows = sessions::Entity::find()
                            .filter(
                                Condition::any()
                                    .add(
                                        Condition::all()
                                            .add(sessions::Column::RefreshExpiresAt.is_null())
                                            .add(sessions::Column::ExpiresAt.lte(now)),
                                    )
                                    .add(
                                        Condition::all()
                                            .add(sessions::Column::RefreshExpiresAt.is_not_null())
                                            .add(sessions::Column::RefreshExpiresAt.lte(now)),
                                    ),
                            )
                            .order_by_asc(sessions::Column::ExpiresAt)
                            .limit(CLEANUP_BATCH_SIZE)
                            .all(tx)
                            .await?;
                        if rows.is_empty() {
                            return Ok::<(u64, Vec<String>, usize), CoreError>((0, Vec::new(), 0));
                        }
                        let raw_len = rows.len();
                        let ids: Vec<String> = rows.iter().map(|s| s.id.clone()).collect();
                        let hashes: Vec<String> =
                            rows.into_iter().map(|s| s.token_hash).collect();
                        let res = sessions::Entity::delete_many()
                            .filter(sessions::Column::Id.is_in(ids))
                            .exec(tx)
                            .await?;
                        Ok((res.rows_affected, hashes, raw_len))
                    })
                })
                .await?;
            if !hashes.is_empty() {
                self.sessions.invalidate_batch(&hashes, &[]).await;
            }
            total_affected += deleted_count;
            if raw_len < CLEANUP_BATCH_SIZE as usize {
                break;
            }
        }

        loop {
            if cancel.is_cancelled() {
                break;
            }
            let (deleted_count, keys, raw_len) = self
                .db
                .write_tx_retry(|tx| {
                    Box::pin(async move {
                        let rows = api_keys::Entity::find()
                            .filter(api_keys::Column::ExpiresAt.lte(now))
                            .order_by_asc(api_keys::Column::Id)
                            .limit(CLEANUP_BATCH_SIZE)
                            .all(tx)
                            .await?;
                        if rows.is_empty() {
                            return Ok::<(u64, Vec<(ApiKeyId, UserId)>, usize), CoreError>((
                                0,
                                Vec::new(),
                                0,
                            ));
                        }
                        let raw_len = rows.len();
                        let ids: Vec<i64> = rows.iter().map(|k| k.id).collect();
                        let key_meta: Vec<(ApiKeyId, UserId)> = rows
                            .into_iter()
                            .filter_map(|k| {
                                k.user_id
                                    .parse::<UserId>()
                                    .ok()
                                    .map(|uid| (ApiKeyId::new(k.id), uid))
                            })
                            .collect();
                        let res = api_keys::Entity::delete_many()
                            .filter(api_keys::Column::Id.is_in(ids))
                            .exec(tx)
                            .await?;
                        Ok((res.rows_affected, key_meta, raw_len))
                    })
                })
                .await?;
            if !keys.is_empty() {
                self.sessions.invalidate_batch(&[], &keys).await;
            }
            total_affected += deleted_count;
            if raw_len < CLEANUP_BATCH_SIZE as usize {
                break;
            }
        }

        let pairing_cutoff = now - chrono::Duration::hours(1);
        loop {
            if cancel.is_cancelled() {
                break;
            }
            let (deleted_count, raw_len) = self
                .db
                .write_tx_retry(|tx| {
                    Box::pin(async move {
                        let rows = device_pairing_codes::Entity::find()
                            .filter(device_pairing_codes::Column::ExpiresAt.lte(pairing_cutoff))
                            .order_by_asc(device_pairing_codes::Column::Id)
                            .limit(CLEANUP_BATCH_SIZE)
                            .all(tx)
                            .await?;
                        if rows.is_empty() {
                            return Ok::<(u64, usize), CoreError>((0, 0));
                        }
                        let raw_len = rows.len();
                        let ids: Vec<i64> = rows.into_iter().map(|r| r.id).collect();
                        let res = device_pairing_codes::Entity::delete_many()
                            .filter(device_pairing_codes::Column::Id.is_in(ids))
                            .exec(tx)
                            .await?;
                        Ok((res.rows_affected, raw_len))
                    })
                })
                .await?;
            total_affected += deleted_count;
            if raw_len < CLEANUP_BATCH_SIZE as usize {
                break;
            }
        }

        Ok(total_affected)
    }

    /// Issue a new session for an already-authenticated user (e.g. OIDC, Plex, Jellyfin, Forward-Auth).
    pub async fn issue_session_for_user(
        &self,
        user_id: UserId,
        provider: &str,
        ip: Option<String>,
        ua: Option<String>,
        lifetime_days: Option<i64>,
    ) -> Result<(AuthPrincipal, String), CoreError> {
        self.issue_session_for_user_with_options(
            user_id,
            provider,
            None,
            ip,
            ua,
            lifetime_days,
            None,
        )
        .await
    }

    /// Issues a session with explicit provider provenance (`auth_provider` + optional
    /// `auth_subject` for Forward-Auth live re-validation) and optionally revokes an existing
    /// session token to prevent session fixation on re-login.
    #[allow(clippy::too_many_arguments)]
    pub async fn issue_session_for_user_with_options(
        &self,
        user_id: UserId,
        provider: &str,
        auth_subject: Option<String>,
        ip: Option<String>,
        ua: Option<String>,
        lifetime_days: Option<i64>,
        previous_session_token: Option<&str>,
    ) -> Result<(AuthPrincipal, String), CoreError> {
        let raw_token = generate_opaque_token();
        let token_hash = sha256_hex(&raw_token);
        let prev_hash = previous_session_token
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(sha256_hex);
        let session_id = SessionId::new_v4();
        let now = Utc::now();
        let days = lifetime_days.unwrap_or(SESSION_LIFETIME_DAYS).clamp(1, 365);
        let expires_at = now + chrono::Duration::days(days);
        let provider_owned: String = provider.chars().take(32).collect();
        let subject_owned = auth_subject.map(|s| s.chars().take(255).collect::<String>());
        let uid_str = user_id.to_string();
        let ua_capped = ua.map(|s| truncate_user_agent(&s));
        let before_epoch = self.sessions.epoch();

        let (result, deleted_prev) = self
            .db
            .write_tx_retry(|tx| {
                let token_hash = token_hash.clone();
                let prev_hash = prev_hash.clone();
                let ip = ip.clone();
                let ua = ua_capped.clone();
                let provider = provider_owned.clone();
                let subject = subject_owned.clone();
                let uid_str = uid_str.clone();
                Box::pin(async move {
                    let user = users::Entity::find_by_id(&uid_str)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("User {user_id} not found")))?;
                    if user.disabled {
                        return Ok::<(Option<AuthPrincipal>, bool), CoreError>((None, false));
                    }

                    let mut deleted_prev = false;
                    if let Some(ref ph) = prev_hash {
                        let res = sessions::Entity::delete_many()
                            .filter(sessions::Column::TokenHash.eq(ph))
                            .exec(tx)
                            .await?;
                        deleted_prev = res.rows_affected > 0;
                    }

                    let mut principal = load_principal_conn(tx, &user).await?;
                    principal.session_token_hash = Some(token_hash.clone());
                    principal.session_provider = Some(provider.clone());
                    principal.session_subject = subject.clone();

                    sessions::ActiveModel {
                        id: Set(session_id.to_string()),
                        user_id: Set(user.id.clone()),
                        token_hash: Set(token_hash),
                        ip_address: Set(ip.clone()),
                        user_agent: Set(ua.clone()),
                        auth_provider: Set(Some(provider.clone())),
                        auth_subject: Set(subject),
                        expires_at: Set(expires_at.fixed_offset()),
                        created_at: Set(now.fixed_offset()),
                        client_kind: Set("web".to_string()),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    record_audit_tx(
                        tx,
                        Some(&user.id),
                        "auth.login",
                        Some(&provider),
                        ip.as_deref(),
                        ua.as_deref(),
                        None,
                    )
                    .await?;
                    Ok((Some(principal), deleted_prev))
                })
            })
            .await?;

        let Some(mut principal) = result else {
            self.record_login_failed(
                Some(&uid_str),
                provider,
                ip.as_deref(),
                ua_capped.as_deref(),
            )
            .await;
            return Err(CoreError::Unauthorized("Account is disabled".to_string()));
        };

        principal.credential_expires_at = Some(expires_at);
        let entry = CachedSession {
            session_id: Some(session_id),
            principal: principal.clone(),
            expires_at,
        };
        if deleted_prev && let Some(ref ph) = prev_hash {
            let new_epoch = self
                .sessions
                .invalidate_and_insert(std::slice::from_ref(ph), token_hash, entry, before_epoch)
                .await;
            principal.auth_epoch = new_epoch;
        } else {
            principal.auth_epoch = before_epoch;
            self.sessions
                .insert_if_epoch(
                    token_hash,
                    CachedSession {
                        session_id: Some(session_id),
                        principal: principal.clone(),
                        expires_at,
                    },
                    before_epoch,
                )
                .await;
        }

        Ok((principal, raw_token))
    }
}
