//! Push device registration, update, deletion, and rate-limited test push enqueueing.
//!
//! Owns `MobilePushService::{list_devices, register_device, update_device, delete_device,
//! send_test_push}` and token/transport/platform validation.
//! Does *not* own outbound HTTP dispatch (`outbox.rs`) or RFC 8291 crypto (`marquee-integrations`).
//! Invariants: hard cap of 10 devices per user; locks `users(uid)` `FOR UPDATE` before child
//! `user_push_devices`; runs live DNS/SSRF validation for UnifiedPush strictly outside DB write
//! transactions; encrypts endpoints/tokens and auth secrets with AAD `mobile_push_device:{id}`.

use chrono::Utc;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set};
use secrecy::{ExposeSecret, SecretString};

use marquee_db::PgLockExt;
use marquee_db::entities::{sessions, user_notifications, user_push_devices, users};
use marquee_integrations::mobile_push::{
    validate_auth_secret, validate_p256dh_public_key, validate_unified_push_endpoint_live,
};

use crate::auth::AuthPrincipal;
use crate::error::CoreError;
use crate::outbox::{OUTBOX_TOPIC_MOBILE_PUSH, OutboxDispatcher, OutboxEventInput};

use super::{
    MAX_PUSH_DEVICES_PER_USER, MobilePushService, PushDeviceView, RegisterPushDeviceInput,
    TEST_PUSH_COOLDOWN_SECS, TestPushResult, UpdatePushDeviceInput, aad_mobile_push_device,
    resolve_caller_session_id_tx, truncate_utf8_chars,
};

pub(super) fn validate_apns_token(raw: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if !(64..=200).contains(&trimmed.len()) || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(CoreError::validation(
            "APNs device token must be 64..=200 hexadecimal characters",
            Some("endpoint_or_token"),
        ));
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn validate_fcm_token(raw: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if !(64..=4096).contains(&trimmed.len())
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'-'))
    {
        return Err(CoreError::validation(
            "FCM device token must be 64..=4096 valid token characters",
            Some("endpoint_or_token"),
        ));
    }
    Ok(trimmed.to_string())
}

fn normalize_platform(raw: &str) -> Result<&'static str, CoreError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ios" => Ok("ios"),
        "android" => Ok("android"),
        _ => Err(CoreError::validation(
            "platform must be 'ios' or 'android'",
            Some("platform"),
        )),
    }
}

fn normalize_transport(raw: &str) -> Result<&'static str, CoreError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "direct_poll" => Ok("direct_poll"),
        "unified_push" => Ok("unified_push"),
        "relay" => Ok("relay"),
        _ => Err(CoreError::validation(
            "transport must be 'direct_poll', 'unified_push', or 'relay'",
            Some("transport"),
        )),
    }
}

fn normalize_apns_env(raw: Option<&str>) -> Result<&'static str, CoreError> {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("production") => Ok("production"),
        Some("sandbox") => Ok("sandbox"),
        _ => Err(CoreError::validation(
            "apns_environment must be 'production' or 'sandbox'",
            Some("apns_environment"),
        )),
    }
}

fn resolve_push_provider(
    platform: &str,
    transport: &str,
    requested: Option<&str>,
) -> Result<&'static str, CoreError> {
    let expected = match (platform, transport) {
        (_, "direct_poll") => "none",
        ("android", "unified_push") => "unified_push",
        ("ios", "unified_push") => {
            return Err(CoreError::validation(
                "unified_push transport is supported on android only",
                Some("transport"),
            ));
        }
        ("ios", "relay") => "apns",
        ("android", "relay") => "fcm",
        _ => {
            return Err(CoreError::validation(
                "Unsupported platform/transport combination",
                Some("transport"),
            ));
        }
    };
    if let Some(req) = requested.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty())
        && req != expected
    {
        return Err(CoreError::validation(
            format!("push_provider must be '{expected}' for platform '{platform}' and transport '{transport}'"),
            Some("push_provider"),
        ));
    }
    Ok(expected)
}

fn normalize_app_version(raw: Option<&str>) -> Option<String> {
    raw.map(|s| truncate_utf8_chars(s, 32))
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
}

fn model_to_view(row: user_push_devices::Model, current_sid: Option<&str>) -> PushDeviceView {
    PushDeviceView {
        id: row.id,
        is_current_session: current_sid.is_some_and(|sid| sid == row.session_id),
        session_id: row.session_id,
        platform: row.platform,
        transport: row.transport,
        push_provider: row.push_provider,
        apns_environment: row.apns_environment,
        has_endpoint_or_token: row.endpoint_or_token_enc.is_some(),
        has_e2e_key: row.e2e_p256dh_b64.is_some() && row.e2e_auth_secret_enc.is_some(),
        app_version: row.app_version,
        last_error: row.last_error,
        last_delivered_at: row.last_delivered_at.map(|dt| dt.with_timezone(&Utc)),
        created_at: row.created_at.with_timezone(&Utc),
        updated_at: row.updated_at.with_timezone(&Utc),
    }
}

struct ValidatedPushMaterial {
    endpoint_or_token: Option<String>,
    e2e_p256dh_b64: Option<String>,
    e2e_auth_secret: Option<String>,
}

async fn validate_push_material_live(
    transport: &str,
    push_provider: &str,
    endpoint_or_token: Option<&SecretString>,
    e2e_p256dh_b64: Option<&str>,
    e2e_auth_secret: Option<&SecretString>,
    allowed_origins: &[String],
) -> Result<ValidatedPushMaterial, CoreError> {
    if transport == "direct_poll" {
        return Ok(ValidatedPushMaterial {
            endpoint_or_token: None,
            e2e_p256dh_b64: None,
            e2e_auth_secret: None,
        });
    }

    let raw_ep = endpoint_or_token
        .map(|s| s.expose_secret().trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::validation(
                "endpoint_or_token is required for unified_push and relay transports",
                Some("endpoint_or_token"),
            )
        })?;

    let clean_ep = match push_provider {
        "unified_push" => {
            let (parsed, _) = validate_unified_push_endpoint_live(raw_ep, allowed_origins)
                .await
                .map_err(|e| CoreError::validation(e.to_string(), Some("endpoint_or_token")))?;
            parsed.to_string()
        }
        "apns" => validate_apns_token(raw_ep)?,
        "fcm" => validate_fcm_token(raw_ep)?,
        _ => {
            return Err(CoreError::validation(
                "Unsupported push provider",
                Some("push_provider"),
            ));
        }
    };

    let clean_p256dh = e2e_p256dh_b64
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::validation(
                "e2e_p256dh_b64 is required for end-to-end encrypted push delivery",
                Some("e2e_p256dh_b64"),
            )
        })?;
    validate_p256dh_public_key(clean_p256dh)
        .map_err(|e| CoreError::validation(e.to_string(), Some("e2e_p256dh_b64")))?;

    let clean_auth = e2e_auth_secret
        .map(|s| s.expose_secret().trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::validation(
                "e2e_auth_secret is required for end-to-end encrypted push delivery",
                Some("e2e_auth_secret"),
            )
        })?;
    validate_auth_secret(clean_auth)
        .map_err(|e| CoreError::validation(e.to_string(), Some("e2e_auth_secret")))?;

    Ok(ValidatedPushMaterial {
        endpoint_or_token: Some(clean_ep),
        e2e_p256dh_b64: Some(clean_p256dh.to_string()),
        e2e_auth_secret: Some(clean_auth.to_string()),
    })
}

impl MobilePushService {
    /// Lists all push devices owned by `principal` (`ReadDb`-only; never exposes secrets).
    pub async fn list_devices(
        &self,
        principal: &AuthPrincipal,
    ) -> Result<Vec<PushDeviceView>, CoreError> {
        principal.require_session()?;
        let conn = self.inner.db.read().conn();
        let current_sid = match principal.session_token_hash.as_deref() {
            Some(hash) => sessions::Entity::find()
                .filter(sessions::Column::TokenHash.eq(hash))
                .one(conn)
                .await?
                .map(|s| s.id),
            None => None,
        };
        let rows = user_push_devices::Entity::find()
            .filter(user_push_devices::Column::UserId.eq(principal.user_id.to_string()))
            .order_by_desc(user_push_devices::Column::UpdatedAt)
            .all(conn)
            .await?;
        Ok(rows
            .into_iter()
            .map(|r| model_to_view(r, current_sid.as_deref()))
            .collect())
    }

    /// Registers a new push device bound to the calling interactive session.
    pub async fn register_device(
        &self,
        principal: &AuthPrincipal,
        input: RegisterPushDeviceInput,
    ) -> Result<PushDeviceView, CoreError> {
        principal.require_session()?;
        let platform = normalize_platform(&input.platform)?;
        let transport = normalize_transport(&input.transport)?;
        let push_provider =
            resolve_push_provider(platform, transport, input.push_provider.as_deref())?;
        let apns_env = normalize_apns_env(input.apns_environment.as_deref())?;
        let app_version = normalize_app_version(input.app_version.as_deref());

        let mobile_cfg = self.inner.settings.get_mobile().await?;
        // Perform live DNS / SSRF validation strictly outside any DB write transaction.
        let material = validate_push_material_live(
            transport,
            push_provider,
            input.endpoint_or_token.as_ref(),
            input.e2e_p256dh_b64.as_deref(),
            input.e2e_auth_secret.as_ref(),
            &mobile_cfg.unified_push_allowed_origins,
        )
        .await?;

        let principal_clone = principal.clone();
        let secret_key = self.inner.secret_key.clone();
        let now = Utc::now().fixed_offset();

        let (saved, current_sid) = self
            .inner
            .db
            .write_tx_retry(|tx| {
                let principal_clone = principal_clone.clone();
                let secret_key = secret_key.clone();
                let app_version = app_version.clone();
                let ep = material.endpoint_or_token.clone();
                let p256dh = material.e2e_p256dh_b64.clone();
                let auth_sec = material.e2e_auth_secret.clone();
                Box::pin(async move {
                    let uid = principal_clone.user_id.to_string();
                    let Some(user) = users::Entity::find_by_id(&uid)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::Unauthorized("User not found".to_string()));
                    };
                    if user.disabled {
                        return Err(CoreError::Forbidden("Account is disabled".to_string()));
                    }
                    let session_id = resolve_caller_session_id_tx(tx, &principal_clone).await?;
                    let existing_count = user_push_devices::Entity::find()
                        .filter(user_push_devices::Column::UserId.eq(&uid))
                        .count(tx)
                        .await?;
                    if existing_count >= MAX_PUSH_DEVICES_PER_USER {
                        return Err(CoreError::validation(
                            format!(
                                "Maximum of {MAX_PUSH_DEVICES_PER_USER} push devices per user reached"
                            ),
                            Some("devices"),
                        ));
                    }

                    let inserted = user_push_devices::ActiveModel {
                        user_id: Set(uid),
                        session_id: Set(session_id.clone()),
                        platform: Set(platform.to_string()),
                        transport: Set(transport.to_string()),
                        push_provider: Set(push_provider.to_string()),
                        apns_environment: Set(apns_env.to_string()),
                        endpoint_or_token_enc: Set(None),
                        e2e_p256dh_b64: Set(p256dh),
                        e2e_auth_secret_enc: Set(None),
                        app_version: Set(app_version),
                        last_error: Set(None),
                        last_delivered_at: Set(None),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    let aad = aad_mobile_push_device(inserted.id);
                    let enc_ep = ep
                        .as_deref()
                        .map(|raw| secret_key.encrypt_with_aad(raw, &aad))
                        .transpose()?;
                    let enc_auth = auth_sec
                        .as_deref()
                        .map(|raw| secret_key.encrypt_with_aad(raw, &aad))
                        .transpose()?;

                    let updated = if enc_ep.is_some() || enc_auth.is_some() {
                        let mut am: user_push_devices::ActiveModel = inserted.into();
                        am.endpoint_or_token_enc = Set(enc_ep);
                        am.e2e_auth_secret_enc = Set(enc_auth);
                        am.update(tx).await?
                    } else {
                        inserted
                    };
                    Ok::<_, CoreError>((updated, session_id))
                })
            })
            .await?;

        Ok(model_to_view(saved, Some(&current_sid)))
    }

    /// Updates an owner-scoped push device, preserving existing secrets when omitted and staying
    /// on a non-`direct_poll` transport.
    pub async fn update_device(
        &self,
        principal: &AuthPrincipal,
        device_id: i64,
        input: UpdatePushDeviceInput,
    ) -> Result<PushDeviceView, CoreError> {
        principal.require_session()?;
        if device_id <= 0 {
            return Err(CoreError::NotFound("Push device not found".to_string()));
        }

        let uid = principal.user_id.to_string();
        let conn = self.inner.db.read().conn();
        let Some(existing_ro) = user_push_devices::Entity::find_by_id(device_id)
            .filter(user_push_devices::Column::UserId.eq(&uid))
            .one(conn)
            .await?
        else {
            return Err(CoreError::NotFound(format!("Push device {device_id} not found")));
        };

        let next_transport = match input.transport.as_deref() {
            Some(t) => normalize_transport(t)?.to_string(),
            None => existing_ro.transport.clone(),
        };
        let next_provider = resolve_push_provider(
            &existing_ro.platform,
            &next_transport,
            input.push_provider.as_deref(),
        )?
        .to_string();
        let next_apns_env = match input.apns_environment.as_deref() {
            Some(env) => normalize_apns_env(Some(env))?.to_string(),
            None => existing_ro.apns_environment.clone(),
        };

        let aad_ro = aad_mobile_push_device(device_id);
        let merged_ep: Option<SecretString> = match input.endpoint_or_token {
            Some(ref s) => Some(s.clone()),
            None if next_transport == existing_ro.transport => existing_ro
                .endpoint_or_token_enc
                .as_deref()
                .map(|ct| self.inner.secret_key.decrypt_with_aad(ct, &aad_ro))
                .transpose()?,
            None => None,
        };
        let merged_p256dh = input
            .e2e_p256dh_b64
            .as_deref()
            .or(existing_ro.e2e_p256dh_b64.as_deref());
        let merged_auth: Option<SecretString> = match input.e2e_auth_secret {
            Some(ref s) => Some(s.clone()),
            None => existing_ro
                .e2e_auth_secret_enc
                .as_deref()
                .map(|ct| self.inner.secret_key.decrypt_with_aad(ct, &aad_ro))
                .transpose()?,
        };

        let mobile_cfg = self.inner.settings.get_mobile().await?;
        let material = validate_push_material_live(
            &next_transport,
            &next_provider,
            merged_ep.as_ref(),
            merged_p256dh,
            merged_auth.as_ref(),
            &mobile_cfg.unified_push_allowed_origins,
        )
        .await?;

        let current_sid = match principal.session_token_hash.as_deref() {
            Some(hash) => sessions::Entity::find()
                .filter(sessions::Column::TokenHash.eq(hash))
                .one(conn)
                .await?
                .map(|s| s.id),
            None => None,
        };
        let next_app_version = match input.app_version {
            Some(ref v) => normalize_app_version(Some(v)),
            None => existing_ro.app_version.clone(),
        };
        let secret_key = self.inner.secret_key.clone();
        let now = Utc::now().fixed_offset();

        let expected_updated_at = existing_ro.updated_at;
        let updated = self
            .inner
            .db
            .write_tx_retry(|tx| {
                let uid = uid.clone();
                let secret_key = secret_key.clone();
                let next_transport = next_transport.clone();
                let next_provider = next_provider.clone();
                let next_apns_env = next_apns_env.clone();
                let next_app_version = next_app_version.clone();
                let ep = material.endpoint_or_token.clone();
                let p256dh = material.e2e_p256dh_b64.clone();
                let auth_sec = material.e2e_auth_secret.clone();
                Box::pin(async move {
                    let Some(user) = users::Entity::find_by_id(&uid)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::Unauthorized("User not found".to_string()));
                    };
                    if user.disabled {
                        return Err(CoreError::Forbidden("Account is disabled".to_string()));
                    }
                    let Some(row) = user_push_devices::Entity::find_by_id(device_id)
                        .filter(user_push_devices::Column::UserId.eq(&uid))
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Push device {device_id} not found"
                        )));
                    };
                    if row.updated_at != expected_updated_at {
                        return Err(CoreError::Conflict(
                            "Push device was modified concurrently; please retry".to_string(),
                        ));
                    }
                    let aad = aad_mobile_push_device(row.id);
                    let enc_ep = ep
                        .as_deref()
                        .map(|raw| secret_key.encrypt_with_aad(raw, &aad))
                        .transpose()?;
                    let enc_auth = auth_sec
                        .as_deref()
                        .map(|raw| secret_key.encrypt_with_aad(raw, &aad))
                        .transpose()?;
                    let mut am: user_push_devices::ActiveModel = row.into();
                    am.transport = Set(next_transport);
                    am.push_provider = Set(next_provider);
                    am.apns_environment = Set(next_apns_env);
                    am.endpoint_or_token_enc = Set(enc_ep);
                    am.e2e_p256dh_b64 = Set(p256dh);
                    am.e2e_auth_secret_enc = Set(enc_auth);
                    am.app_version = Set(next_app_version);
                    am.last_error = Set(None);
                    am.updated_at = Set(now);
                    Ok::<_, CoreError>(am.update(tx).await?)
                })
            })
            .await?;

        Ok(model_to_view(updated, current_sid.as_deref()))
    }

    /// Deletes an owner-scoped push device (cascading any attached Live Activities).
    pub async fn delete_device(
        &self,
        principal: &AuthPrincipal,
        device_id: i64,
    ) -> Result<(), CoreError> {
        principal.require_session()?;
        if device_id <= 0 {
            return Err(CoreError::NotFound("Push device not found".to_string()));
        }
        let uid = principal.user_id.to_string();
        self.inner
            .db
            .write_tx_retry(|tx| {
                let uid = uid.clone();
                Box::pin(async move {
                    let Some(user) = users::Entity::find_by_id(&uid)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::Unauthorized("User not found".to_string()));
                    };
                    if user.disabled {
                        return Err(CoreError::Forbidden("Account is disabled".to_string()));
                    }
                    let res = user_push_devices::Entity::delete_many()
                        .filter(user_push_devices::Column::Id.eq(device_id))
                        .filter(user_push_devices::Column::UserId.eq(&uid))
                        .exec(tx)
                        .await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Push device {device_id} not found"
                        )));
                    }
                    Ok::<(), CoreError>(())
                })
            })
            .await
    }

    /// Enqueues a rate-limited end-to-end encrypted test push to one owner-scoped device.
    pub async fn send_test_push(
        &self,
        principal: &AuthPrincipal,
        device_id: i64,
    ) -> Result<TestPushResult, CoreError> {
        principal.require_session()?;
        if device_id <= 0 {
            return Err(CoreError::NotFound("Push device not found".to_string()));
        }
        let uid = principal.user_id.to_string();
        let Some(dev_ro) = user_push_devices::Entity::find_by_id(device_id)
            .filter(user_push_devices::Column::UserId.eq(&uid))
            .one(self.inner.db.read().conn())
            .await?
        else {
            return Err(CoreError::NotFound(format!("Push device {device_id} not found")));
        };
        if dev_ro.transport == "direct_poll" {
            return Err(CoreError::validation(
                "Test push requires unified_push or relay transport",
                Some("transport"),
            ));
        }
        if dev_ro.transport == "relay" {
            let mobile_cfg = self.inner.settings.get_mobile_view().await?;
            if !mobile_cfg.relay_effective_enabled {
                return Err(CoreError::validation(
                    "Push relay is disabled or not configured on this server",
                    Some("transport"),
                ));
            }
        }
        let cooldown_key = (principal.user_id, device_id);
        let entry = self
            .inner
            .test_push_cooldown
            .entry(cooldown_key)
            .or_insert(())
            .await;
        if !entry.is_fresh() {
            return Err(CoreError::TooManyRequests(format!(
                "Please wait {TEST_PUSH_COOLDOWN_SECS} seconds between test pushes for this device"
            )));
        }

        let now = Utc::now().fixed_offset();
        let tx_res = self
            .inner
            .db
            .write_tx_retry(|tx| {
                let uid = uid.clone();
                Box::pin(async move {
                    let Some(user) = users::Entity::find_by_id(&uid)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::Unauthorized("User not found".to_string()));
                    };
                    if user.disabled {
                        return Err(CoreError::Forbidden("Account is disabled".to_string()));
                    }
                    let Some(dev) = user_push_devices::Entity::find_by_id(device_id)
                        .filter(user_push_devices::Column::UserId.eq(&uid))
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Push device {device_id} not found"
                        )));
                    };
                    if dev.transport == "direct_poll" {
                        return Err(CoreError::validation(
                            "Test push requires unified_push or relay transport",
                            Some("transport"),
                        ));
                    }
                    let notif = user_notifications::ActiveModel {
                        user_id: Set(uid),
                        category: Set("test".to_string()),
                        title: Set("Marquee Test Push".to_string()),
                        body: Set("End-to-end encrypted push delivery is working.".to_string()),
                        deep_link: Set(None),
                        metadata_json: Set(None),
                        read_at: Set(None),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_MOBILE_PUSH.to_string(),
                            dedup_key: Some(format!("mobile_push_test:{}:{}", dev.id, notif.id)),
                            payload: serde_json::json!({
                                "kind": "notification",
                                "notification_id": notif.id,
                                "device_id": dev.id,
                            }),
                        },
                    )
                    .await?;
                    Ok::<i64, CoreError>(notif.id)
                })
            })
            .await;

        let notification_id = match tx_res {
            Ok(id) => id,
            Err(err) => {
                self.inner.test_push_cooldown.invalidate(&cooldown_key).await;
                return Err(err);
            }
        };
        Ok(TestPushResult {
            queued: true,
            notification_id,
            device_id,
        })
    }
}
