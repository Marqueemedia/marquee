//! Personal API key lifecycle, live-permission scope enforcement, and authentication.
//!
//! Owns creating, updating, listing, deleting, and authenticating personal API keys.
//! Does *not* own interactive cookie sessions (`sessions.rs`) or HTTP header extraction
//! (`marquee-server/src/middleware.rs`).
//! Invariants: requested scopes must be a subset of the owner's live permissions inside the
//! write transaction (preventing latent privilege escalation); expired keys do not count toward
//! the per-user key cap; update/delete broadcast `AuthInvalidation::ApiKey` for live SSE cleanup.

use marquee_db::PgLockExt;
use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, EntityTrait,
    PaginatorTrait, QueryFilter, QueryOrder, Set,
};

use marquee_db::entities::{api_keys, users};
use marquee_domain::{ApiKeyId, UserId, permissions::ALL_PERMISSIONS};

use crate::crypto::{generate_opaque_token, sha256_hex};
use crate::error::CoreError;

use super::{
    ApiKeySummary, AuditContext, AuthMethod, AuthPrincipal, AuthService, load_principal_conn,
    record_audit_tx,
};

const API_KEY_PREFIX: &str = "mqk_";
const MAX_API_KEYS_PER_USER: u64 = 50;

impl AuthService {
    pub async fn create_api_key(
        &self,
        user_id: UserId,
        name: &str,
        scopes: Option<Vec<String>>,
    ) -> Result<(ApiKeySummary, String), CoreError> {
        self.create_api_key_with_audit(user_id, name, scopes, AuditContext::default())
            .await
    }

    pub async fn create_api_key_with_audit(
        &self,
        user_id: UserId,
        name: &str,
        scopes: Option<Vec<String>>,
        audit: AuditContext,
    ) -> Result<(ApiKeySummary, String), CoreError> {
        self.create_api_key_with_options(user_id, name, scopes, None, audit)
            .await
    }

    pub async fn create_api_key_with_options(
        &self,
        user_id: UserId,
        name: &str,
        scopes: Option<Vec<String>>,
        expires_at: Option<DateTime<Utc>>,
        audit: AuditContext,
    ) -> Result<(ApiKeySummary, String), CoreError> {
        let clean_name = name.trim();
        if clean_name.is_empty() || clean_name.len() > 128 {
            return Err(CoreError::validation(
                "API key name must be between 1 and 128 characters",
                Some("name"),
            ));
        }
        if clean_name.chars().any(char::is_control) {
            return Err(CoreError::validation(
                "API key name must not contain control characters",
                Some("name"),
            ));
        }
        if let Some(exp) = expires_at {
            let now_utc = Utc::now();
            if exp <= now_utc {
                return Err(CoreError::validation(
                    "expires_at must be in the future",
                    Some("expires_at"),
                ));
            }
            if exp > now_utc + chrono::Duration::days(3650) {
                return Err(CoreError::validation(
                    "expires_at must not be more than 10 years in the future",
                    Some("expires_at"),
                ));
            }
        }

        let clean_scopes = match scopes {
            Some(list) => {
                let mut deduped = BTreeSet::new();
                for item in list {
                    let trimmed = item.trim();
                    if !trimmed.is_empty() {
                        if !ALL_PERMISSIONS.contains(&trimmed) {
                            return Err(CoreError::validation(
                                format!("Unknown permission scope '{trimmed}'"),
                                Some("scopes"),
                            ));
                        }
                        deduped.insert(trimmed.to_string());
                    }
                }
                if deduped.is_empty() {
                    return Err(CoreError::validation(
                        "Scoped API keys must include at least one valid permission; omit scopes for an unrestricted key",
                        Some("scopes"),
                    ));
                }
                Some(deduped.into_iter().collect::<Vec<_>>())
            }
            None => None,
        };

        let raw_key = format!("{API_KEY_PREFIX}{}", generate_opaque_token());
        let key_prefix: String = raw_key.chars().take(12).collect();
        let key_hash = sha256_hex(&raw_key);
        let scopes_json = clean_scopes
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| CoreError::Internal(e.into()))?;
        let now = Utc::now().fixed_offset();
        let expires_fixed = expires_at.map(|dt| dt.fixed_offset());

        let inserted = self
            .db
            .write_tx(|tx| {
                let uid = user_id.to_string();
                let name = clean_name.to_string();
                let prefix = key_prefix.clone();
                let hash = key_hash.clone();
                let scopes_list = clean_scopes.clone();
                let scopes_json = scopes_json.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    let Some(user) = users::Entity::find_by_id(&uid)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound("User not found".to_string()));
                    };
                    if user.disabled {
                        return Err(CoreError::Forbidden("Account is disabled".to_string()));
                    }

                    // Prevent minting latent scopes the user does not currently hold (IAM-13).
                    if let Some(ref requested_scopes) = scopes_list {
                        let live_principal = load_principal_conn(tx, &user).await?;
                        for scope in requested_scopes {
                            if !live_principal.has_permission(scope) {
                                return Err(CoreError::Forbidden(format!(
                                    "Cannot grant API key scope '{scope}' that your account does not hold"
                                )));
                            }
                        }
                    }

                    // Exclude already-expired keys from the active key cap (IAM-13).
                    let existing_count = api_keys::Entity::find()
                        .filter(api_keys::Column::UserId.eq(&uid))
                        .filter(
                            Condition::any()
                                .add(api_keys::Column::ExpiresAt.is_null())
                                .add(api_keys::Column::ExpiresAt.gt(now)),
                        )
                        .count(tx)
                        .await?;
                    if existing_count >= MAX_API_KEYS_PER_USER {
                        return Err(CoreError::validation(
                            format!("Cannot exceed {MAX_API_KEYS_PER_USER} active API keys per user"),
                            Some("name"),
                        ));
                    }

                    let row = api_keys::ActiveModel {
                        user_id: Set(uid.clone()),
                        name: Set(name),
                        key_prefix: Set(prefix),
                        key_hash: Set(hash),
                        scopes_json: Set(scopes_json),
                        expires_at: Set(expires_fixed),
                        last_used_at: Set(None),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    record_audit_tx(
                        tx,
                        Some(&uid),
                        "api_key.created",
                        None,
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(serde_json::json!({
                            "api_key_id": row.id,
                            "name": row.name,
                            "scopes": scopes_list,
                            "expires_at": expires_at.map(|dt| dt.to_rfc3339()),
                        })),
                    )
                    .await?;
                    Ok::<_, CoreError>(row)
                })
            })
            .await?;

        Ok((
            ApiKeySummary {
                id: ApiKeyId::new(inserted.id),
                name: inserted.name,
                key_prefix: inserted.key_prefix,
                scopes: clean_scopes,
                expires_at: inserted.expires_at.map(|dt| dt.with_timezone(&Utc)),
                last_used_at: None,
                created_at: inserted.created_at.with_timezone(&Utc),
            },
            raw_key,
        ))
    }

    pub async fn update_api_key_with_audit(
        &self,
        user_id: UserId,
        id: ApiKeyId,
        name: Option<&str>,
        scopes: Option<Option<Vec<String>>>,
        expires_at: Option<Option<DateTime<Utc>>>,
        audit: AuditContext,
    ) -> Result<ApiKeySummary, CoreError> {
        let clean_name = match name {
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() || trimmed.len() > 128 {
                    return Err(CoreError::validation(
                        "API key name must be between 1 and 128 characters",
                        Some("name"),
                    ));
                }
                if trimmed.chars().any(char::is_control) {
                    return Err(CoreError::validation(
                        "API key name must not contain control characters",
                        Some("name"),
                    ));
                }
                Some(trimmed.to_string())
            }
            None => None,
        };

        let clean_scopes_vec: Option<Option<Vec<String>>> = match scopes {
            None => None,
            Some(None) => Some(None),
            Some(Some(list)) => {
                let mut deduped = BTreeSet::new();
                for item in list {
                    let trimmed = item.trim();
                    if !trimmed.is_empty() {
                        if !ALL_PERMISSIONS.contains(&trimmed) {
                            return Err(CoreError::validation(
                                format!("Unknown permission scope '{trimmed}'"),
                                Some("scopes"),
                            ));
                        }
                        deduped.insert(trimmed.to_string());
                    }
                }
                if deduped.is_empty() {
                    return Err(CoreError::validation(
                        "Scoped API keys must include at least one valid permission; set scopes to null for an unrestricted key",
                        Some("scopes"),
                    ));
                }
                Some(Some(deduped.into_iter().collect::<Vec<_>>()))
            }
        };

        let clean_scopes_update: Option<Option<String>> = match &clean_scopes_vec {
            None => None,
            Some(None) => Some(None),
            Some(Some(list)) => {
                let encoded =
                    serde_json::to_string(list).map_err(|e| CoreError::Internal(e.into()))?;
                Some(Some(encoded))
            }
        };

        if let Some(Some(exp)) = expires_at {
            let now_utc = Utc::now();
            if exp <= now_utc {
                return Err(CoreError::validation(
                    "expires_at must be in the future",
                    Some("expires_at"),
                ));
            }
            if exp > now_utc + chrono::Duration::days(3650) {
                return Err(CoreError::validation(
                    "expires_at must not be more than 10 years in the future",
                    Some("expires_at"),
                ));
            }
        }

        let updated = self
            .db
            .write_tx(|tx| {
                let uid = user_id.to_string();
                let clean_name = clean_name.clone();
                let clean_scopes_vec = clean_scopes_vec.clone();
                let clean_scopes_update = clean_scopes_update.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    let Some(user) = users::Entity::find_by_id(&uid)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound("User not found".to_string()));
                    };
                    if user.disabled {
                        return Err(CoreError::Forbidden("Account is disabled".to_string()));
                    }

                    if let Some(Some(ref requested_scopes)) = clean_scopes_vec {
                        let live_principal = load_principal_conn(tx, &user).await?;
                        for scope in requested_scopes {
                            if !live_principal.has_permission(scope) {
                                return Err(CoreError::Forbidden(format!(
                                    "Cannot grant API key scope '{scope}' that your account does not hold"
                                )));
                            }
                        }
                    }

                    let Some(existing) = api_keys::Entity::find()
                        .filter(api_keys::Column::Id.eq(id.as_i64()))
                        .filter(api_keys::Column::UserId.eq(&uid))
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound("API key not found".to_string()));
                    };

                    if let Some(existing_exp) = existing.expires_at
                        && existing_exp.with_timezone(&Utc) <= Utc::now()
                    {
                        return Err(CoreError::Conflict(
                            "Cannot modify an expired API key; create a new key instead"
                                .to_string(),
                        ));
                    }

                    let mut active: api_keys::ActiveModel = existing.into();
                    if let Some(n) = clean_name {
                        active.name = Set(n);
                    }
                    if let Some(sc) = clean_scopes_update {
                        active.scopes_json = Set(sc);
                    }
                    if let Some(exp) = expires_at {
                        active.expires_at = Set(exp.map(|dt| dt.fixed_offset()));
                    }
                    let saved = active.update(tx).await?;
                    let saved_scopes = saved
                        .scopes_json
                        .as_deref()
                        .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok());
                    record_audit_tx(
                        tx,
                        Some(&uid),
                        "api_key.updated",
                        None,
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(serde_json::json!({
                            "api_key_id": saved.id,
                            "name": saved.name,
                            "scopes": saved_scopes,
                            "expires_at": saved.expires_at.map(|dt| dt.with_timezone(&Utc).to_rfc3339()),
                        })),
                    )
                    .await?;
                    Ok::<_, CoreError>(saved)
                })
            })
            .await?;

        self.sessions.invalidate_api_key(id, user_id).await;

        Ok(ApiKeySummary {
            id: ApiKeyId::new(updated.id),
            name: updated.name,
            key_prefix: updated.key_prefix,
            scopes: updated
                .scopes_json
                .as_deref()
                .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok()),
            expires_at: updated.expires_at.map(|dt| dt.with_timezone(&Utc)),
            last_used_at: updated.last_used_at.map(|dt| dt.with_timezone(&Utc)),
            created_at: updated.created_at.with_timezone(&Utc),
        })
    }

    pub async fn list_api_keys(&self, user_id: UserId) -> Result<Vec<ApiKeySummary>, CoreError> {
        let rows = api_keys::Entity::find()
            .filter(api_keys::Column::UserId.eq(user_id.to_string()))
            .order_by_desc(api_keys::Column::CreatedAt)
            .all(self.db.read().conn())
            .await?;

        Ok(rows
            .into_iter()
            .map(|r| ApiKeySummary {
                id: ApiKeyId::new(r.id),
                name: r.name,
                key_prefix: r.key_prefix,
                scopes: r
                    .scopes_json
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok()),
                expires_at: r.expires_at.map(|dt| dt.with_timezone(&Utc)),
                last_used_at: r.last_used_at.map(|dt| dt.with_timezone(&Utc)),
                created_at: r.created_at.with_timezone(&Utc),
            })
            .collect())
    }

    pub async fn delete_api_key(&self, user_id: UserId, id: ApiKeyId) -> Result<(), CoreError> {
        self.delete_api_key_with_audit(user_id, id, AuditContext::default())
            .await
    }

    pub async fn delete_api_key_with_audit(
        &self,
        user_id: UserId,
        id: ApiKeyId,
        audit: AuditContext,
    ) -> Result<(), CoreError> {
        self.db
            .write_tx(|tx| {
                let uid = user_id.to_string();
                let audit = audit.clone();
                Box::pin(async move {
                    let res = api_keys::Entity::delete_many()
                        .filter(api_keys::Column::Id.eq(id.as_i64()))
                        .filter(api_keys::Column::UserId.eq(&uid))
                        .exec(tx)
                        .await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound("API key not found".to_string()));
                    }
                    record_audit_tx(
                        tx,
                        Some(&uid),
                        "api_key.deleted",
                        None,
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(serde_json::json!({ "api_key_id": id.as_i64() })),
                    )
                    .await?;
                    Ok(())
                })
            })
            .await?;
        self.touch_caches.api_keys.invalidate(&id.as_i64()).await;
        self.sessions.invalidate_api_key(id, user_id).await;
        Ok(())
    }

    pub async fn authenticate_api_key(&self, raw_key: &str) -> Result<AuthPrincipal, CoreError> {
        let trimmed = raw_key.trim();
        if trimmed.is_empty()
            || trimmed.starts_with(super::DEVICE_ACCESS_TOKEN_PREFIX)
            || trimmed.starts_with(super::DEVICE_REFRESH_TOKEN_PREFIX)
        {
            return Err(CoreError::Unauthorized("Invalid API key".to_string()));
        }
        let before_epoch = self.sessions.epoch();
        let hash = sha256_hex(trimmed);
        let Some(key_row) = api_keys::Entity::find()
            .filter(api_keys::Column::KeyHash.eq(&hash))
            .one(self.db.read().conn())
            .await?
        else {
            return Err(CoreError::Unauthorized("Invalid API key".to_string()));
        };

        let expires_at = key_row.expires_at.map(|exp| exp.with_timezone(&Utc));
        if let Some(exp) = expires_at
            && exp <= Utc::now()
        {
            return Err(CoreError::Unauthorized("API key has expired".to_string()));
        }

        let Some(user) = users::Entity::find_by_id(&key_row.user_id)
            .one(self.db.read().conn())
            .await?
        else {
            return Err(CoreError::Unauthorized(
                "API key owner not found".to_string(),
            ));
        };
        if user.disabled {
            return Err(CoreError::Forbidden("Account is disabled".to_string()));
        }

        let mut principal = load_principal_conn(self.db.read().conn(), &user).await?;
        principal.api_key_id = Some(ApiKeyId::new(key_row.id));
        principal.credential_expires_at = expires_at;
        principal.auth_epoch = before_epoch;
        if let Some(scopes_raw) = key_row.scopes_json.as_deref() {
            let Ok(scopes) = serde_json::from_str::<Vec<String>>(scopes_raw) else {
                return Err(CoreError::Unauthorized(
                    "API key has invalid scopes".to_string(),
                ));
            };
            if scopes.is_empty() {
                return Err(CoreError::Unauthorized(
                    "API key has empty scopes".to_string(),
                ));
            }
            let allowed: BTreeSet<String> = scopes.into_iter().collect();
            principal.permissions.retain(|p| allowed.contains(p));
            principal.auth_method = AuthMethod::ApiKey { scoped: true };
        } else {
            principal.auth_method = AuthMethod::ApiKey { scoped: false };
        }

        let touch_entry = self.touch_caches.api_keys.entry(key_row.id).or_insert(()).await;
        if touch_entry.is_fresh() {
            let key_id = key_row.id;
            let db = self.db.clone();
            let fut = async move {
                let now = Utc::now().fixed_offset();
                let _ = db
                    .write_tx(|tx| {
                        Box::pin(async move {
                            api_keys::Entity::update_many()
                                .col_expr(
                                    api_keys::Column::LastUsedAt,
                                    sea_orm::sea_query::Expr::value(Some(now)),
                                )
                                .filter(api_keys::Column::Id.eq(key_id))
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

        Ok(principal)
    }
}
