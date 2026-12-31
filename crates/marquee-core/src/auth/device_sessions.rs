//! Interactive mobile device sessions (`mqd_` / `mqr_`), rotation, and pairing codes.
//!
//! Owns `DeviceSessionMeta`, `DeviceSessionTokens`, `PairingQrResult`, `DeviceCodeResult`,
//! `DeviceCodePollOutcome`, shared `insert_device_session_tx`, and `AuthService` methods for
//! authentication, issuance, single-use refresh rotation with replay revocation, web-QR pairing,
//! and device-code pairing.
//! Does *not* own cookie browser sessions (`auth::sessions`) or API keys (`auth::api_keys`).
//! Invariants: canonical PG lock order is always `users(uid)` FOR UPDATE before locking
//! `sessions` or `device_pairing_codes`; `mqd_` access tokens expire in 24h and never work as
//! API keys; `mqr_` refresh tokens rotate atomically with 90d sliding TTL and revoke the entire
//! session on replay; `last_seen_at` touches are debounced (5 min) off the request path.

use std::fmt;

use chrono::{DateTime, Utc};
use rand::RngExt;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseTransaction, EntityTrait, PaginatorTrait,
    QueryFilter, Set, sea_query::Expr,
};
use serde::Serialize;
use serde_json::json;
use url::form_urlencoded;

use marquee_db::PgLockExt;
use marquee_db::entities::{device_pairing_codes, sessions, users};
use marquee_domain::{SessionId, UserId};

use crate::crypto::{generate_opaque_token, sha256_hex};
use crate::error::CoreError;

use super::audit::truncate_user_agent;
use super::{
    AuditContext, AuthMethod, AuthPrincipal, AuthService, CachedSession, load_principal_conn,
    record_audit_tx,
};

pub const DEVICE_ACCESS_TOKEN_PREFIX: &str = "mqd_";
pub const DEVICE_REFRESH_TOKEN_PREFIX: &str = "mqr_";

pub const DEVICE_ACCESS_TTL_HOURS: i64 = 24;
pub const DEVICE_REFRESH_TTL_DAYS: i64 = 90;
pub const WEB_QR_TTL_MINS: i64 = 5;
pub const DEVICE_CODE_TTL_MINS: i64 = 10;
pub const MAX_ACTIVE_PAIRING_CODES_PER_USER: u64 = 5;

const CROCKFORD_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

#[derive(Debug, Clone)]
pub struct DeviceSessionMeta {
    pub platform: String,
    pub device_name: String,
    pub device_model: Option<String>,
    pub app_version: Option<String>,
}

pub(super) struct ValidatedDeviceMeta {
    pub(super) platform: String,
    pub(super) client_kind: String,
    pub(super) device_name: String,
    pub(super) device_model: Option<String>,
    pub(super) app_version: Option<String>,
}

impl DeviceSessionMeta {
    pub fn validate(&self) -> Result<(), CoreError> {
        self.clone().validated().map(|_| ())
    }

    pub(super) fn validated(self) -> Result<ValidatedDeviceMeta, CoreError> {
        let platform = self.platform.trim().to_ascii_lowercase();
        let client_kind = match platform.as_str() {
            "ios" => "mobile_ios",
            "android" => "mobile_android",
            _ => {
                return Err(CoreError::validation(
                    "platform must be 'ios' or 'android'",
                    Some("platform"),
                ));
            }
        };
        let device_name = self.device_name.trim();
        if device_name.is_empty()
            || device_name.chars().count() > 128
            || device_name.chars().any(char::is_control)
        {
            return Err(CoreError::validation(
                "device_name must be between 1 and 128 non-control characters",
                Some("device_name"),
            ));
        }
        let device_model = clean_optional_field(self.device_model, 128, "device_model")?;
        let app_version = clean_optional_field(self.app_version, 32, "app_version")?;
        Ok(ValidatedDeviceMeta {
            platform,
            client_kind: client_kind.to_string(),
            device_name: device_name.to_string(),
            device_model,
            app_version,
        })
    }
}

fn clean_optional_field(
    raw: Option<String>,
    max_chars: usize,
    field: &'static str,
) -> Result<Option<String>, CoreError> {
    let Some(s) = raw else {
        return Ok(None);
    };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > max_chars || trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            format!("{field} must be at most {max_chars} non-control characters"),
            Some(field),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

#[derive(Clone, Serialize)]
pub struct DeviceSessionTokens {
    pub session_id: SessionId,
    pub access_token: String,
    pub refresh_token: String,
    pub access_expires_at: DateTime<Utc>,
    pub refresh_expires_at: DateTime<Utc>,
}

impl fmt::Debug for DeviceSessionTokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceSessionTokens")
            .field("session_id", &self.session_id)
            .field("access_token", &"[REDACTED]")
            .field("refresh_token", &"[REDACTED]")
            .field("access_expires_at", &self.access_expires_at)
            .field("refresh_expires_at", &self.refresh_expires_at)
            .finish()
    }
}

#[derive(Clone, Serialize)]
pub struct PairingQrResult {
    pub code: String,
    pub qr_payload: String,
    pub expires_at: DateTime<Utc>,
}

impl fmt::Debug for PairingQrResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingQrResult")
            .field("code", &"[REDACTED]")
            .field("qr_payload", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

#[derive(Clone, Serialize)]
pub struct DeviceCodeResult {
    pub device_code_secret: String,
    pub user_code: String,
    pub expires_at: DateTime<Utc>,
    pub poll_interval_secs: u32,
}

impl fmt::Debug for DeviceCodeResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceCodeResult")
            .field("device_code_secret", &"[REDACTED]")
            .field("user_code", &self.user_code)
            .field("expires_at", &self.expires_at)
            .field("poll_interval_secs", &self.poll_interval_secs)
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct DeviceCodePollOutcome {
    pub status: String,
    pub principal: Option<AuthPrincipal>,
    pub tokens: Option<DeviceSessionTokens>,
}

fn generate_crockford_code(len: usize) -> String {
    let mut rng = rand::rng();
    let mut out = String::with_capacity(len);
    for _ in 0..len {
        out.push(CROCKFORD_ALPHABET[rng.random_range(0..32usize)] as char);
    }
    out
}

fn format_hyphenated(raw: &str, group: usize) -> String {
    if raw.len() <= group {
        return raw.to_string();
    }
    format!("{}-{}", &raw[..group], &raw[group..])
}

/// Normalizes a Crockford Base32 pairing code (uppercases, strips hyphens/spaces, maps `I/L->1`, `O->0`).
fn normalize_pairing_code(raw: &str, expected_len: usize) -> Result<String, CoreError> {
    let mut norm = String::with_capacity(expected_len);
    for ch in raw.chars() {
        if matches!(ch, '-' | ' ' | '\t') {
            continue;
        }
        let mapped = match ch.to_ascii_uppercase() {
            'I' | 'L' => '1',
            'O' => '0',
            c if c.is_ascii_alphanumeric() && c != 'U' => c,
            _ => {
                return Err(CoreError::validation(
                    "Invalid pairing code format",
                    Some("code"),
                ));
            }
        };
        norm.push(mapped);
    }
    if norm.len() != expected_len {
        return Err(CoreError::validation(
            "Invalid pairing code length",
            Some("code"),
        ));
    }
    Ok(norm)
}

pub(super) struct GeneratedDeviceSession {
    pub(super) session_id: SessionId,
    pub(super) access_token: String,
    pub(super) refresh_token: String,
    pub(super) access_hash: String,
    pub(super) refresh_hash: String,
    pub(super) access_expires_at: DateTime<Utc>,
    pub(super) refresh_expires_at: DateTime<Utc>,
    pub(super) now: DateTime<Utc>,
}

impl GeneratedDeviceSession {
    pub(super) fn new() -> Self {
        let now = Utc::now();
        let access_token = format!("{DEVICE_ACCESS_TOKEN_PREFIX}{}", generate_opaque_token());
        let refresh_token = format!("{DEVICE_REFRESH_TOKEN_PREFIX}{}", generate_opaque_token());
        Self {
            session_id: SessionId::new_v4(),
            access_hash: sha256_hex(&access_token),
            refresh_hash: sha256_hex(&refresh_token),
            access_token,
            refresh_token,
            access_expires_at: now + chrono::Duration::hours(DEVICE_ACCESS_TTL_HOURS),
            refresh_expires_at: now + chrono::Duration::days(DEVICE_REFRESH_TTL_DAYS),
            now,
        }
    }

    pub(super) fn into_tokens(self) -> DeviceSessionTokens {
        DeviceSessionTokens {
            session_id: self.session_id,
            access_token: self.access_token,
            refresh_token: self.refresh_token,
            access_expires_at: self.access_expires_at,
            refresh_expires_at: self.refresh_expires_at,
        }
    }
}

fn build_qr_payload(public_base_url: Option<&str>, formatted_code: &str, instance_id: &str) -> String {
    let mut pairs = form_urlencoded::Serializer::new(String::new());
    if let Some(base) = public_base_url.map(str::trim).filter(|s| !s.is_empty()) {
        pairs.append_pair("url", base.trim_end_matches('/'));
    }
    pairs.append_pair("code", formatted_code);
    pairs.append_pair("instance_id", instance_id);
    format!("marquee-pair://v1?{}", pairs.finish())
}

/// Inserts a mobile device `sessions` row, loads its `AuthPrincipal` with
/// `AuthMethod::DeviceSession`, and writes the matching audit log entry inside the caller's tx.
/// Precondition: caller MUST already hold `users(user.id)` `FOR UPDATE` on PostgreSQL.
#[allow(clippy::too_many_arguments)]
pub(super) async fn insert_device_session_tx(
    tx: &DatabaseTransaction,
    user: &users::Model,
    issued: &GeneratedDeviceSession,
    provider: &str,
    auth_subject: Option<String>,
    audit_event: &str,
    client_kind: &str,
    device_name: Option<String>,
    device_model: Option<String>,
    app_version: Option<String>,
    ip: Option<&str>,
    ua: Option<&str>,
) -> Result<AuthPrincipal, CoreError> {
    sessions::ActiveModel {
        id: Set(issued.session_id.to_string()),
        user_id: Set(user.id.clone()),
        token_hash: Set(issued.access_hash.clone()),
        ip_address: Set(ip.map(str::to_string)),
        user_agent: Set(ua.map(str::to_string)),
        auth_provider: Set(Some(provider.to_string())),
        auth_subject: Set(auth_subject.clone()),
        expires_at: Set(issued.access_expires_at.fixed_offset()),
        created_at: Set(issued.now.fixed_offset()),
        client_kind: Set(client_kind.to_string()),
        device_name: Set(device_name.clone()),
        device_model: Set(device_model),
        app_version: Set(app_version),
        refresh_token_hash: Set(Some(issued.refresh_hash.clone())),
        previous_refresh_token_hash: Set(None),
        refresh_expires_at: Set(Some(issued.refresh_expires_at.fixed_offset())),
        last_seen_at: Set(Some(issued.now.fixed_offset())),
    }
    .insert(tx)
    .await?;

    let mut principal = load_principal_conn(tx, user).await?;
    principal.auth_method = AuthMethod::DeviceSession;
    principal.session_token_hash = Some(issued.access_hash.clone());
    principal.session_provider = Some(provider.to_string());
    principal.session_subject = auth_subject;

    record_audit_tx(
        tx,
        Some(&user.id),
        audit_event,
        Some(provider),
        ip,
        ua,
        Some(json!({
            "session_id": issued.session_id.to_string(),
            "client_kind": client_kind,
            "device_name": device_name,
        })),
    )
    .await?;

    Ok(principal)
}

impl AuthService {
    /// Authenticates an interactive mobile device session from an `Authorization: Bearer mqd_...` token.
    pub async fn authenticate_device_session(
        &self,
        raw_token: &str,
    ) -> Result<AuthPrincipal, CoreError> {
        let trimmed = raw_token.trim();
        if !trimmed.starts_with(DEVICE_ACCESS_TOKEN_PREFIX)
            || trimmed.len() <= DEVICE_ACCESS_TOKEN_PREFIX.len()
        {
            return Err(CoreError::Unauthorized(
                "Invalid or expired device session".to_string(),
            ));
        }
        let token_hash = sha256_hex(trimmed);
        let now = Utc::now();

        if self.sessions.is_token_hash_revoked(&token_hash).await {
            return Err(CoreError::Unauthorized(
                "Invalid or expired device session".to_string(),
            ));
        }

        if let Some((cached, cache_epoch)) = self.sessions.get_with_epoch(&token_hash).await {
            if cached.expires_at > now && cached.principal.auth_method == AuthMethod::DeviceSession {
                let mut principal = cached.principal;
                principal.credential_expires_at = Some(cached.expires_at);
                principal.auth_epoch = cache_epoch;
                self.touch_device_session_debounced(token_hash).await;
                return Ok(principal);
            }
            if cached.expires_at <= now {
                self.sessions.invalidate(&token_hash).await;
            }
        }

        let before_epoch = self.sessions.epoch();

        let Some(sess) = sessions::Entity::find()
            .filter(sessions::Column::TokenHash.eq(&token_hash))
            .one(self.db.read().conn())
            .await?
        else {
            return Err(CoreError::Unauthorized(
                "Invalid or expired device session".to_string(),
            ));
        };

        if sess.client_kind == "web" {
            return Err(CoreError::Unauthorized(
                "Invalid device session".to_string(),
            ));
        }

        let expires_at = sess.expires_at.with_timezone(&Utc);
        if expires_at <= now {
            return Err(CoreError::Unauthorized(
                "Device session access token expired".to_string(),
            ));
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
        principal.auth_method = AuthMethod::DeviceSession;
        principal.session_token_hash = Some(token_hash.clone());
        principal.session_provider = sess.auth_provider;
        principal.session_subject = sess.auth_subject;
        principal.credential_expires_at = Some(expires_at);
        principal.auth_epoch = before_epoch;

        self.sessions
            .insert_if_epoch(
                token_hash.clone(),
                CachedSession {
                    session_id: sess.id.parse().ok(),
                    principal: principal.clone(),
                    expires_at,
                },
                before_epoch,
            )
            .await;

        self.touch_device_session_debounced(token_hash).await;
        Ok(principal)
    }

    async fn touch_device_session_debounced(&self, token_hash: String) {
        let entry = self
            .touch_caches
            .device_sessions
            .entry(token_hash.clone())
            .or_insert(())
            .await;
        if !entry.is_fresh() {
            return;
        }
        let db = self.db.clone();
        let fut = async move {
            let now = Utc::now().fixed_offset();
            let _ = db
                .write_tx_retry(|tx| {
                    let h = token_hash.clone();
                    Box::pin(async move {
                        sessions::Entity::update_many()
                            .col_expr(sessions::Column::LastSeenAt, Expr::value(Some(now)))
                            .filter(sessions::Column::TokenHash.eq(h))
                            .exec(tx)
                            .await?;
                        Ok::<(), sea_orm::DbErr>(())
                    })
                })
                .await;
        };
        if let Some(tracker) = &self.task_tracker {
            tracker.spawn(fut);
        } else {
            tokio::spawn(fut);
        }
    }

    pub(super) async fn cache_device_session(
        &self,
        mut principal: AuthPrincipal,
        issued: GeneratedDeviceSession,
        before_epoch: u64,
    ) -> (AuthPrincipal, DeviceSessionTokens) {
        principal.credential_expires_at = Some(issued.access_expires_at);
        principal.auth_epoch = before_epoch;
        let session_id = issued.session_id;
        self.sessions
            .insert_if_epoch(
                issued.access_hash.clone(),
                CachedSession {
                    session_id: Some(session_id),
                    principal: principal.clone(),
                    expires_at: issued.access_expires_at,
                },
                before_epoch,
            )
            .await;
        (principal, issued.into_tokens())
    }

    /// Issues a new interactive mobile device session (`mqd_` access + `mqr_` refresh token pair)
    /// for an already-authenticated user.
    pub async fn issue_device_session_for_user(
        &self,
        user_id: UserId,
        provider: &str,
        auth_subject: Option<String>,
        meta: DeviceSessionMeta,
        ip: Option<String>,
        ua: Option<String>,
    ) -> Result<(AuthPrincipal, DeviceSessionTokens), CoreError> {
        let valid = meta.validated()?;
        let issued = GeneratedDeviceSession::new();
        let provider_owned: String = provider.chars().take(32).collect();
        let subject_owned = auth_subject.map(|s| s.chars().take(255).collect::<String>());
        let uid_str = user_id.to_string();
        let ua_capped = ua.map(|s| truncate_user_agent(&s));
        let before_epoch = self.sessions.epoch();

        let result = self
            .db
            .write_tx_retry(|tx| {
                let access_hash = issued.access_hash.clone();
                let refresh_hash = issued.refresh_hash.clone();
                let session_id = issued.session_id;
                let access_expires_at = issued.access_expires_at;
                let refresh_expires_at = issued.refresh_expires_at;
                let now = issued.now;
                let ip = ip.clone();
                let ua = ua_capped.clone();
                let provider = provider_owned.clone();
                let subject = subject_owned.clone();
                let uid_str = uid_str.clone();
                let client_kind = valid.client_kind.clone();
                let device_name = valid.device_name.clone();
                let device_model = valid.device_model.clone();
                let app_version = valid.app_version.clone();
                Box::pin(async move {
                    let user = users::Entity::find_by_id(&uid_str)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("User {user_id} not found")))?;
                    if user.disabled {
                        return Ok::<Option<AuthPrincipal>, CoreError>(None);
                    }
                    let tmp_gen = GeneratedDeviceSession {
                        session_id,
                        access_token: String::new(),
                        refresh_token: String::new(),
                        access_hash,
                        refresh_hash,
                        access_expires_at,
                        refresh_expires_at,
                        now,
                    };
                    let principal = insert_device_session_tx(
                        tx,
                        &user,
                        &tmp_gen,
                        &provider,
                        subject,
                        "auth.device_login",
                        &client_kind,
                        Some(device_name),
                        device_model,
                        app_version,
                        ip.as_deref(),
                        ua.as_deref(),
                    )
                    .await?;
                    Ok(Some(principal))
                })
            })
            .await?;

        let Some(principal) = result else {
            return Err(CoreError::Unauthorized("Account is disabled".to_string()));
        };
        Ok(self.cache_device_session(principal, issued, before_epoch).await)
    }

    /// Rotates a mobile device session using a single-use `mqr_` refresh token.
    /// Replaying a previously rotated refresh token immediately revokes the entire session.
    pub async fn refresh_device_session(
        &self,
        raw_refresh_token: &str,
        app_version: Option<&str>,
        ip: Option<String>,
        ua: Option<String>,
    ) -> Result<(AuthPrincipal, DeviceSessionTokens), CoreError> {
        let trimmed = raw_refresh_token.trim();
        if !trimmed.starts_with(DEVICE_REFRESH_TOKEN_PREFIX)
            || trimmed.len() <= DEVICE_REFRESH_TOKEN_PREFIX.len()
        {
            return Err(CoreError::Unauthorized("Invalid refresh token".to_string()));
        }
        let clean_app_version =
            clean_optional_field(app_version.map(str::to_string), 32, "app_version")?;
        let presented_hash = sha256_hex(trimmed);
        let issued = GeneratedDeviceSession::new();
        let ua_capped = ua.map(|s| truncate_user_agent(&s));
        let before_epoch = self.sessions.epoch();

        enum RefreshOutcome {
            Rotated {
                principal: Box<AuthPrincipal>,
                session_id: SessionId,
                old_access_hash: String,
            },
            ReplayRevoked {
                session_id: SessionId,
                old_access_hash: String,
            },
            Invalid {
                msg: &'static str,
                deleted_access_hash: Option<String>,
            },
        }

        let outcome = self
            .db
            .write_tx_retry(|tx| {
                let presented_hash = presented_hash.clone();
                let new_access_hash = issued.access_hash.clone();
                let new_refresh_hash = issued.refresh_hash.clone();
                let access_expires_at = issued.access_expires_at;
                let refresh_expires_at = issued.refresh_expires_at;
                let now = issued.now;
                let clean_app_version = clean_app_version.clone();
                let ip = ip.clone();
                let ua = ua_capped.clone();
                Box::pin(async move {
                    // Canonical PG lock order: peek unlocked -> lock `users(uid)` -> lock `sessions`.
                    let Some(peek) = sessions::Entity::find()
                        .filter(
                            Condition::any()
                                .add(sessions::Column::RefreshTokenHash.eq(&presented_hash))
                                .add(
                                    sessions::Column::PreviousRefreshTokenHash.eq(&presented_hash),
                                ),
                        )
                        .one(tx)
                        .await?
                    else {
                        return Ok::<RefreshOutcome, CoreError>(RefreshOutcome::Invalid {
                            msg: "Invalid or expired refresh token",
                            deleted_access_hash: None,
                        });
                    };

                    let user_opt = users::Entity::find_by_id(&peek.user_id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?;

                    let Some(sess) = sessions::Entity::find_by_id(&peek.id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Ok(RefreshOutcome::Invalid {
                            msg: "Invalid or expired refresh token",
                            deleted_access_hash: None,
                        });
                    };

                    let old_access_hash = sess.token_hash.clone();
                    let session_uid = sess.user_id.clone();
                    let session_id: SessionId = sess.id.parse().map_err(|e| {
                        CoreError::Internal(anyhow::anyhow!("Invalid session UUID: {e}"))
                    })?;

                    // Replay of a previously rotated token -> kill the entire session immediately.
                    if sess.previous_refresh_token_hash.as_deref() == Some(presented_hash.as_str()) {
                        sessions::Entity::delete_by_id(&sess.id).exec(tx).await?;
                        record_audit_tx(
                            tx,
                            Some(&session_uid),
                            "security.device_refresh_replay",
                            sess.auth_provider.as_deref(),
                            ip.as_deref(),
                            ua.as_deref(),
                            Some(json!({ "session_id": sess.id })),
                        )
                        .await?;
                        return Ok(RefreshOutcome::ReplayRevoked {
                            session_id,
                            old_access_hash,
                        });
                    }

                    if sess.refresh_token_hash.as_deref() != Some(presented_hash.as_str()) {
                        return Ok(RefreshOutcome::Invalid {
                            msg: "Invalid or expired refresh token",
                            deleted_access_hash: None,
                        });
                    }

                    let ref_exp = sess.refresh_expires_at.map(|d| d.with_timezone(&Utc));
                    if ref_exp.is_none_or(|exp| exp <= now) || sess.client_kind == "web" {
                        sessions::Entity::delete_by_id(&sess.id).exec(tx).await?;
                        return Ok(RefreshOutcome::Invalid {
                            msg: "Refresh token expired",
                            deleted_access_hash: Some(old_access_hash),
                        });
                    }

                    let Some(user) = user_opt else {
                        sessions::Entity::delete_by_id(&sess.id).exec(tx).await?;
                        return Ok(RefreshOutcome::Invalid {
                            msg: "Account not found",
                            deleted_access_hash: Some(old_access_hash),
                        });
                    };
                    if user.disabled {
                        sessions::Entity::delete_by_id(&sess.id).exec(tx).await?;
                        return Ok(RefreshOutcome::Invalid {
                            msg: "Account is disabled",
                            deleted_access_hash: Some(old_access_hash),
                        });
                    }

                    let auth_provider = sess.auth_provider.clone();
                    let auth_subject = sess.auth_subject.clone();

                    let mut am: sessions::ActiveModel = sess.into();
                    am.token_hash = Set(new_access_hash.clone());
                    am.refresh_token_hash = Set(Some(new_refresh_hash));
                    am.previous_refresh_token_hash = Set(Some(presented_hash));
                    am.expires_at = Set(access_expires_at.fixed_offset());
                    am.refresh_expires_at = Set(Some(refresh_expires_at.fixed_offset()));
                    am.last_seen_at = Set(Some(now.fixed_offset()));
                    if let Some(ip_val) = ip.clone() {
                        am.ip_address = Set(Some(ip_val));
                    }
                    if let Some(ua_val) = ua.clone() {
                        am.user_agent = Set(Some(ua_val));
                    }
                    if let Some(ver) = clean_app_version {
                        am.app_version = Set(Some(ver));
                    }
                    am.update(tx).await?;

                    let mut principal = load_principal_conn(tx, &user).await?;
                    principal.auth_method = AuthMethod::DeviceSession;
                    principal.session_token_hash = Some(new_access_hash);
                    principal.session_provider = auth_provider.clone();
                    principal.session_subject = auth_subject;

                    record_audit_tx(
                        tx,
                        Some(&user.id),
                        "auth.device_refresh",
                        auth_provider.as_deref(),
                        ip.as_deref(),
                        ua.as_deref(),
                        Some(json!({ "session_id": session_id.to_string() })),
                    )
                    .await?;

                    Ok(RefreshOutcome::Rotated {
                        principal: Box::new(principal),
                        session_id,
                        old_access_hash,
                    })
                })
            })
            .await?;

        match outcome {
            RefreshOutcome::Rotated {
                mut principal,
                session_id,
                old_access_hash,
            } => {
                principal.credential_expires_at = Some(issued.access_expires_at);
                let entry = CachedSession {
                    session_id: Some(session_id),
                    principal: (*principal).clone(),
                    expires_at: issued.access_expires_at,
                };
                let new_epoch = self
                    .sessions
                    .invalidate_and_insert(
                        std::slice::from_ref(&old_access_hash),
                        issued.access_hash.clone(),
                        entry,
                        before_epoch,
                    )
                    .await;
                principal.auth_epoch = new_epoch;
                let mut tokens = issued.into_tokens();
                tokens.session_id = session_id;
                Ok((*principal, tokens))
            }
            RefreshOutcome::ReplayRevoked {
                session_id,
                old_access_hash,
            } => {
                self.sessions
                    .revoke_session_id_and_hash(session_id, old_access_hash)
                    .await;
                Err(CoreError::Unauthorized(
                    "Refresh token replay detected; session revoked".to_string(),
                ))
            }
            RefreshOutcome::Invalid {
                msg,
                deleted_access_hash,
            } => {
                if let Some(h) = deleted_access_hash {
                    self.sessions.invalidate(&h).await;
                }
                Err(CoreError::Unauthorized(msg.to_string()))
            }
        }
    }

    /// Revokes the active session matching `session_token_hash` (used by device logout).
    pub async fn logout_device_session(
        &self,
        session_token_hash: &str,
        audit: AuditContext,
    ) -> Result<(), CoreError> {
        let h = session_token_hash.to_string();
        let ua_capped = audit.user_agent.map(|s| truncate_user_agent(&s));
        let deleted = self
            .db
            .write_tx_retry(|tx| {
                let h = h.clone();
                let ip = audit.ip_address.clone();
                let ua = ua_capped.clone();
                Box::pin(async move {
                    let Some(peek) = sessions::Entity::find()
                        .filter(sessions::Column::TokenHash.eq(&h))
                        .one(tx)
                        .await?
                    else {
                        return Ok::<bool, CoreError>(false);
                    };
                    let uid = peek.user_id.clone();
                    let _ = users::Entity::find_by_id(&uid)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?;
                    if let Some(sess) = sessions::Entity::find()
                        .filter(sessions::Column::TokenHash.eq(&h))
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    {
                        let provider = sess.auth_provider.clone();
                        let sid = sess.id.clone();
                        sessions::Entity::delete_by_id(&sess.id).exec(tx).await?;
                        record_audit_tx(
                            tx,
                            Some(&uid),
                            "auth.logout",
                            provider.as_deref(),
                            ip.as_deref(),
                            ua.as_deref(),
                            Some(json!({ "session_id": sid, "device_logout": true })),
                        )
                        .await?;
                        return Ok(true);
                    }
                    Ok(false)
                })
            })
            .await?;
        if deleted {
            self.sessions
                .revoke_token_hash_immediately(session_token_hash.to_string())
                .await;
        }
        Ok(())
    }

    /// Creates a short-lived single-use web-initiated QR pairing code (`flow = 'web_qr'`).
    pub async fn create_web_qr_pairing(
        &self,
        user_id: UserId,
        public_base_url: Option<&str>,
        instance_id: &str,
        audit: AuditContext,
    ) -> Result<PairingQrResult, CoreError> {
        let raw_code = generate_crockford_code(8);
        let code_hash = sha256_hex(&raw_code);
        let formatted_code = format_hyphenated(&raw_code, 4);
        let now = Utc::now();
        let expires_at = now + chrono::Duration::minutes(WEB_QR_TTL_MINS);
        let uid_str = user_id.to_string();
        let ua_capped = audit.user_agent.map(|s| truncate_user_agent(&s));

        self.db
            .write_tx_retry(|tx| {
                let uid_str = uid_str.clone();
                let code_hash = code_hash.clone();
                let ip = audit.ip_address.clone();
                let ua = ua_capped.clone();
                Box::pin(async move {
                    let Some(user) = users::Entity::find_by_id(&uid_str)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound("User not found".to_string()));
                    };
                    if user.disabled {
                        return Err(CoreError::Forbidden("Account is disabled".to_string()));
                    }

                    device_pairing_codes::Entity::delete_many()
                        .filter(device_pairing_codes::Column::UserId.eq(&uid_str))
                        .filter(device_pairing_codes::Column::Flow.eq("web_qr"))
                        .filter(device_pairing_codes::Column::ExpiresAt.lte(now.fixed_offset()))
                        .exec(tx)
                        .await?;

                    let active_count = device_pairing_codes::Entity::find()
                        .filter(device_pairing_codes::Column::UserId.eq(&uid_str))
                        .filter(device_pairing_codes::Column::Flow.eq("web_qr"))
                        .filter(device_pairing_codes::Column::Status.eq("pending"))
                        .filter(device_pairing_codes::Column::ExpiresAt.gt(now.fixed_offset()))
                        .count(tx)
                        .await?;
                    if active_count >= MAX_ACTIVE_PAIRING_CODES_PER_USER {
                        return Err(CoreError::TooManyRequests(
                            "Too many active pairing codes; wait for one to expire".to_string(),
                        ));
                    }

                    device_pairing_codes::ActiveModel {
                        flow: Set("web_qr".to_string()),
                        code_hash: Set(code_hash),
                        device_secret_hash: Set(None),
                        user_id: Set(Some(uid_str.clone())),
                        status: Set("pending".to_string()),
                        device_name: Set(None),
                        device_model: Set(None),
                        platform: Set(None),
                        app_version: Set(None),
                        expires_at: Set(expires_at.fixed_offset()),
                        created_at: Set(now.fixed_offset()),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    record_audit_tx(
                        tx,
                        Some(&uid_str),
                        "security.device_pair_created",
                        None,
                        ip.as_deref(),
                        ua.as_deref(),
                        None,
                    )
                    .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await?;

        Ok(PairingQrResult {
            qr_payload: build_qr_payload(public_base_url, &formatted_code, instance_id),
            code: formatted_code,
            expires_at,
        })
    }

    /// Atomically claims a web-initiated QR pairing code and issues a new mobile device session.
    pub async fn claim_web_qr_pairing(
        &self,
        raw_code: &str,
        meta: DeviceSessionMeta,
        ip: Option<String>,
        ua: Option<String>,
    ) -> Result<(AuthPrincipal, DeviceSessionTokens), CoreError> {
        let valid = meta.validated()?;
        let norm_code = normalize_pairing_code(raw_code, 8)?;
        let code_hash = sha256_hex(&norm_code);
        let issued = GeneratedDeviceSession::new();
        let ua_capped = ua.map(|s| truncate_user_agent(&s));
        let before_epoch = self.sessions.epoch();

        let principal = self
            .db
            .write_tx_retry(|tx| {
                let code_hash = code_hash.clone();
                let access_hash = issued.access_hash.clone();
                let refresh_hash = issued.refresh_hash.clone();
                let session_id = issued.session_id;
                let access_expires_at = issued.access_expires_at;
                let refresh_expires_at = issued.refresh_expires_at;
                let now = issued.now;
                let plat = valid.platform.clone();
                let device_name = valid.device_name.clone();
                let device_model = valid.device_model.clone();
                let app_version = valid.app_version.clone();
                let client_kind = valid.client_kind.clone();
                let ip = ip.clone();
                let ua = ua_capped.clone();
                Box::pin(async move {
                    // Canonical PG lock order: peek unlocked -> lock `users(uid)` -> lock pairing row.
                    let Some(peek) = device_pairing_codes::Entity::find()
                        .filter(device_pairing_codes::Column::CodeHash.eq(&code_hash))
                        .filter(device_pairing_codes::Column::Flow.eq("web_qr"))
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::Unauthorized(
                            "Invalid or expired pairing code".to_string(),
                        ));
                    };
                    let Some(uid_str) = peek.user_id.clone() else {
                        return Err(CoreError::Unauthorized(
                            "Pairing code is missing user owner".to_string(),
                        ));
                    };
                    let Some(user) = users::Entity::find_by_id(&uid_str)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::Unauthorized(
                            "Pairing user no longer exists".to_string(),
                        ));
                    };
                    let Some(row) = device_pairing_codes::Entity::find_by_id(peek.id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::Unauthorized(
                            "Invalid or expired pairing code".to_string(),
                        ));
                    };
                    if row.status != "pending" || row.expires_at.with_timezone(&Utc) <= now {
                        return Err(CoreError::Unauthorized(
                            "Pairing code is expired or already used".to_string(),
                        ));
                    }
                    if user.disabled {
                        return Err(CoreError::Forbidden("Account is disabled".to_string()));
                    }

                    let mut am: device_pairing_codes::ActiveModel = row.into();
                    am.status = Set("claimed".to_string());
                    am.platform = Set(Some(plat));
                    am.device_name = Set(Some(device_name.clone()));
                    am.device_model = Set(device_model.clone());
                    am.app_version = Set(app_version.clone());
                    am.update(tx).await?;

                    let tmp_gen = GeneratedDeviceSession {
                        session_id,
                        access_token: String::new(),
                        refresh_token: String::new(),
                        access_hash,
                        refresh_hash,
                        access_expires_at,
                        refresh_expires_at,
                        now,
                    };
                    insert_device_session_tx(
                        tx,
                        &user,
                        &tmp_gen,
                        "pair_qr",
                        None,
                        "security.device_paired",
                        &client_kind,
                        Some(device_name),
                        device_model,
                        app_version,
                        ip.as_deref(),
                        ua.as_deref(),
                    )
                    .await
                })
            })
            .await?;

        Ok(self.cache_device_session(principal, issued, before_epoch).await)
    }

    /// Initiates a couch/no-camera device-code pairing request (`flow = 'device_code'`).
    pub async fn start_device_code_pairing(
        &self,
        meta: DeviceSessionMeta,
    ) -> Result<DeviceCodeResult, CoreError> {
        let valid = meta.validated()?;
        let device_code_secret = generate_opaque_token();
        let secret_hash = sha256_hex(&device_code_secret);
        let now = Utc::now();
        let expires_at = now + chrono::Duration::minutes(DEVICE_CODE_TTL_MINS);

        for attempt in 0..3 {
            let raw_user_code = generate_crockford_code(6);
            let code_hash = sha256_hex(&raw_user_code);
            let user_code = format_hyphenated(&raw_user_code, 3);
            let res = self
                .db
                .write_tx_retry(|tx| {
                    let code_hash = code_hash.clone();
                    let secret_hash = secret_hash.clone();
                    let plat = valid.platform.clone();
                    let device_name = valid.device_name.clone();
                    let device_model = valid.device_model.clone();
                    let app_version = valid.app_version.clone();
                    Box::pin(async move {
                        device_pairing_codes::ActiveModel {
                            flow: Set("device_code".to_string()),
                            code_hash: Set(code_hash),
                            device_secret_hash: Set(Some(secret_hash)),
                            user_id: Set(None),
                            status: Set("pending".to_string()),
                            device_name: Set(Some(device_name)),
                            device_model: Set(device_model),
                            platform: Set(Some(plat)),
                            app_version: Set(app_version),
                            expires_at: Set(expires_at.fixed_offset()),
                            created_at: Set(now.fixed_offset()),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                        Ok::<(), sea_orm::DbErr>(())
                    })
                })
                .await;
            match res {
                Ok(()) => {
                    return Ok(DeviceCodeResult {
                        device_code_secret,
                        user_code,
                        expires_at,
                        poll_interval_secs: 5,
                    });
                }
                Err(err) if attempt < 2 && crate::error::is_unique_violation(&err) => continue,
                Err(err) => return Err(err.into()),
            }
        }
        Err(CoreError::Internal(anyhow::anyhow!(
            "Failed to generate unique device pairing code"
        )))
    }

    /// Approves or denies a pending device-code pairing request from an authenticated session.
    pub async fn approve_device_code_pairing(
        &self,
        user_id: UserId,
        raw_user_code: &str,
        approve: bool,
        audit: AuditContext,
    ) -> Result<(), CoreError> {
        let norm_code = normalize_pairing_code(raw_user_code, 6)?;
        let code_hash = sha256_hex(&norm_code);
        let now = Utc::now();
        let uid_str = user_id.to_string();
        let ua_capped = audit.user_agent.map(|s| truncate_user_agent(&s));

        self.db
            .write_tx_retry(|tx| {
                let code_hash = code_hash.clone();
                let uid_str = uid_str.clone();
                let ip = audit.ip_address.clone();
                let ua = ua_capped.clone();
                Box::pin(async move {
                    let Some(user) = users::Entity::find_by_id(&uid_str)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound("User not found".to_string()));
                    };
                    if user.disabled {
                        return Err(CoreError::Forbidden("Account is disabled".to_string()));
                    }

                    let Some(row) = device_pairing_codes::Entity::find()
                        .filter(device_pairing_codes::Column::CodeHash.eq(&code_hash))
                        .filter(device_pairing_codes::Column::Flow.eq("device_code"))
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(
                            "Device code not found or expired".to_string(),
                        ));
                    };

                    if row.status != "pending" || row.expires_at.with_timezone(&Utc) <= now {
                        return Err(CoreError::Conflict(
                            "Device code is expired or already handled".to_string(),
                        ));
                    }

                    let next_status = if approve { "approved" } else { "denied" };
                    let device_name = row.device_name.clone();
                    let mut am: device_pairing_codes::ActiveModel = row.into();
                    am.user_id = Set(Some(uid_str.clone()));
                    am.status = Set(next_status.to_string());
                    am.update(tx).await?;

                    record_audit_tx(
                        tx,
                        Some(&uid_str),
                        if approve {
                            "security.device_code_approved"
                        } else {
                            "security.device_code_denied"
                        },
                        None,
                        ip.as_deref(),
                        ua.as_deref(),
                        Some(json!({ "device_name": device_name })),
                    )
                    .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await
    }

    /// Polls a device-code pairing secret. On approval, atomically claims it and issues tokens once.
    pub async fn poll_device_code_pairing(
        &self,
        raw_device_secret: &str,
        ip: Option<String>,
        ua: Option<String>,
    ) -> Result<DeviceCodePollOutcome, CoreError> {
        let trimmed = raw_device_secret.trim();
        if trimmed.is_empty() {
            return Err(CoreError::validation(
                "device_code_secret is required",
                Some("device_code_secret"),
            ));
        }
        let secret_hash = sha256_hex(trimmed);
        let now = Utc::now();

        let Some(peek) = device_pairing_codes::Entity::find()
            .filter(device_pairing_codes::Column::DeviceSecretHash.eq(&secret_hash))
            .filter(device_pairing_codes::Column::Flow.eq("device_code"))
            .one(self.db.read().conn())
            .await?
        else {
            return Ok(DeviceCodePollOutcome {
                status: "expired".to_string(),
                principal: None,
                tokens: None,
            });
        };

        if peek.expires_at.with_timezone(&Utc) <= now
            || matches!(peek.status.as_str(), "expired" | "claimed")
        {
            return Ok(DeviceCodePollOutcome {
                status: "expired".to_string(),
                principal: None,
                tokens: None,
            });
        }
        if peek.status == "pending" {
            return Ok(DeviceCodePollOutcome {
                status: "pending".to_string(),
                principal: None,
                tokens: None,
            });
        }
        if peek.status == "denied" {
            return Ok(DeviceCodePollOutcome {
                status: "denied".to_string(),
                principal: None,
                tokens: None,
            });
        }

        let issued = GeneratedDeviceSession::new();
        let ua_capped = ua.map(|s| truncate_user_agent(&s));
        let before_epoch = self.sessions.epoch();

        let claimed = self
            .db
            .write_tx_retry(|tx| {
                let secret_hash = secret_hash.clone();
                let access_hash = issued.access_hash.clone();
                let refresh_hash = issued.refresh_hash.clone();
                let session_id = issued.session_id;
                let access_expires_at = issued.access_expires_at;
                let refresh_expires_at = issued.refresh_expires_at;
                let now = issued.now;
                let ip = ip.clone();
                let ua = ua_capped.clone();
                Box::pin(async move {
                    // Canonical PG lock order: peek unlocked -> lock `users(uid)` -> lock pairing row.
                    let Some(tx_peek) = device_pairing_codes::Entity::find()
                        .filter(device_pairing_codes::Column::DeviceSecretHash.eq(&secret_hash))
                        .filter(device_pairing_codes::Column::Flow.eq("device_code"))
                        .one(tx)
                        .await?
                    else {
                        return Ok::<Option<AuthPrincipal>, CoreError>(None);
                    };
                    let Some(uid_str) = tx_peek.user_id.clone() else {
                        return Ok(None);
                    };
                    let Some(user) = users::Entity::find_by_id(&uid_str)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Ok(None);
                    };
                    let Some(row) = device_pairing_codes::Entity::find_by_id(tx_peek.id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Ok(None);
                    };
                    if row.status != "approved" || row.expires_at.with_timezone(&Utc) <= now {
                        return Ok(None);
                    }
                    if user.disabled {
                        return Err(CoreError::Forbidden("Account is disabled".to_string()));
                    }

                    let client_kind = match row.platform.as_deref() {
                        Some("ios") => "mobile_ios",
                        _ => "mobile_android",
                    };
                    let device_name = row.device_name.clone();
                    let device_model = row.device_model.clone();
                    let app_version = row.app_version.clone();

                    let mut am: device_pairing_codes::ActiveModel = row.into();
                    am.status = Set("claimed".to_string());
                    am.update(tx).await?;

                    let tmp_gen = GeneratedDeviceSession {
                        session_id,
                        access_token: String::new(),
                        refresh_token: String::new(),
                        access_hash,
                        refresh_hash,
                        access_expires_at,
                        refresh_expires_at,
                        now,
                    };
                    let principal = insert_device_session_tx(
                        tx,
                        &user,
                        &tmp_gen,
                        "pair_code",
                        None,
                        "security.device_paired",
                        client_kind,
                        device_name,
                        device_model,
                        app_version,
                        ip.as_deref(),
                        ua.as_deref(),
                    )
                    .await?;
                    Ok(Some(principal))
                })
            })
            .await?;

        let Some(principal) = claimed else {
            return Ok(DeviceCodePollOutcome {
                status: "expired".to_string(),
                principal: None,
                tokens: None,
            });
        };

        let (principal, tokens) = self.cache_device_session(principal, issued, before_epoch).await;
        Ok(DeviceCodePollOutcome {
            status: "approved".to_string(),
            principal: Some(principal),
            tokens: Some(tokens),
        })
    }
}
