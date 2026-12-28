//! Per-user revocable calendar iCal feed tokens (and legacy instance token helpers) owned by [`AuthService`].
//!
//! Owns `user_calendar_tokens` encryption/rotation/read-only verification and legacy
//! `CONFIG_KEY_CALENDAR_FEED_TOKEN` access. Does *not* own `.ics` rendering
//! (`crate::read_models::calendar`) or general application settings (`crate::settings`).
//! Invariants: `GET` paths strictly use `ReadDb`; verification rejects disabled accounts
//! and users who no longer hold `calendar.view`.

use chrono::Utc;
use marquee_db::PgLockExt;
use marquee_db::entities::{user_calendar_tokens, users};
use marquee_domain::UserId;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, Set, sea_query::OnConflict};
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use super::{AuditContext, AuthService, load_principal_conn, record_audit_tx};
use crate::config_store::ConfigStore;
use crate::error::CoreError;

pub const CONFIG_KEY_CALENDAR_FEED_TOKEN: &str = "auth.calendar_feed_token";
const CALENDAR_TOKEN_SCHEMA_VERSION: i32 = 1;

fn user_calendar_token_aad(user_id: UserId) -> Vec<u8> {
    format!("user_calendar_tokens:{user_id}").into_bytes()
}

fn constant_time_eq_secret(a: &str, b: &str) -> bool {
    let ha = Sha256::digest(a.as_bytes());
    let hb = Sha256::digest(b.as_bytes());
    bool::from(ha.as_slice().ct_eq(hb.as_slice()))
}

impl AuthService {
    fn require_config_store(&self) -> Result<&ConfigStore, CoreError> {
        self.config_store.as_ref().ok_or_else(|| {
            CoreError::Internal(anyhow::anyhow!(
                "AuthService requires ConfigStore for calendar token encryption"
            ))
        })
    }

    /// Reads the legacy encrypted instance calendar iCal feed token without writing (`ReadDb`).
    pub async fn get_calendar_feed_token(&self) -> Result<Option<String>, CoreError> {
        let token = self
            .require_config_store()?
            .get_secret(CONFIG_KEY_CALENDAR_FEED_TOKEN)
            .await?
            .map(|s| s.expose_secret().trim().to_string())
            .filter(|s| !s.is_empty());
        Ok(token)
    }

    /// Returns the legacy encrypted instance calendar iCal feed token, generating one on first fetch.
    #[cfg(test)]
    pub async fn get_or_create_calendar_feed_token(&self) -> Result<String, CoreError> {
        if let Some(existing) = self.get_calendar_feed_token().await? {
            return Ok(existing);
        }
        let _guard = self.calendar_token_lock.lock().await;
        if let Some(existing) = self.get_calendar_feed_token().await? {
            return Ok(existing);
        }
        let token = format!("mqc_{}", crate::crypto::generate_opaque_token());
        self.require_config_store()?
            .set_secret(
                CONFIG_KEY_CALENDAR_FEED_TOKEN,
                &SecretString::from(token.clone()),
                CALENDAR_TOKEN_SCHEMA_VERSION,
            )
            .await?;
        Ok(token)
    }

    /// Generates and persists a fresh legacy encrypted instance calendar iCal feed token.
    pub async fn rotate_calendar_feed_token(&self) -> Result<String, CoreError> {
        let _guard = self.calendar_token_lock.lock().await;
        let token = format!("mqc_{}", crate::crypto::generate_opaque_token());
        self.require_config_store()?
            .set_secret(
                CONFIG_KEY_CALENDAR_FEED_TOKEN,
                &SecretString::from(token.clone()),
                CALENDAR_TOKEN_SCHEMA_VERSION,
            )
            .await?;
        Ok(token)
    }

    /// Reads the authenticated user's personal calendar iCal feed token without writing (`ReadDb`).
    pub async fn get_user_calendar_feed_token(
        &self,
        user_id: UserId,
    ) -> Result<Option<String>, CoreError> {
        let config = self.require_config_store()?;
        let conn = self.db.read().conn();
        let Some(row) = user_calendar_tokens::Entity::find_by_id(user_id.to_string())
            .one(conn)
            .await?
        else {
            return Ok(None);
        };
        let aad = user_calendar_token_aad(user_id);
        let plain = config
            .secret_key()
            .decrypt_with_aad(&row.token_enc, &aad)
            .map_err(CoreError::from)?;
        let trimmed = plain.expose_secret().trim().to_string();
        Ok((!trimmed.is_empty()).then_some(trimmed))
    }

    /// Mints or rotates the authenticated user's personal revocable calendar iCal feed token.
    /// Verifies live `calendar.view` permission and records `calendar.feed_token_rotated`
    /// atomically inside the same write transaction.
    pub async fn rotate_user_calendar_feed_token(
        &self,
        user_id: UserId,
        audit: &AuditContext,
    ) -> Result<String, CoreError> {
        let config = self.require_config_store()?;
        let raw_token = format!("mqc_{}", crate::crypto::generate_opaque_token());
        let token_hash = crate::crypto::sha256_hex(&raw_token);
        let aad = user_calendar_token_aad(user_id);
        let token_enc = config
            .secret_key()
            .encrypt_with_aad(&raw_token, &aad)
            .map_err(CoreError::Internal)?;
        let now = Utc::now().fixed_offset();
        let uid_str = user_id.to_string();

        self.db
            .write_tx_retry(|tx| {
                let uid_str = uid_str.clone();
                let token_hash = token_hash.clone();
                let token_enc = token_enc.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    // Canonical PG lock order: lock `users(uid)` FOR UPDATE before upserting
                    // `user_calendar_tokens` and inserting `audit_logs` (prevents 40P01).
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
                    let principal = load_principal_conn(tx, &user).await?;
                    if !principal.has_permission("calendar.view") {
                        return Err(CoreError::Forbidden(
                            "Missing required permission 'calendar.view'".to_string(),
                        ));
                    }
                    let model = user_calendar_tokens::ActiveModel {
                        user_id: Set(uid_str.clone()),
                        token_hash: Set(token_hash),
                        token_enc: Set(token_enc),
                        created_at: Set(now),
                        updated_at: Set(now),
                    };
                    user_calendar_tokens::Entity::insert(model)
                        .on_conflict(
                            OnConflict::column(user_calendar_tokens::Column::UserId)
                                .update_columns([
                                    user_calendar_tokens::Column::TokenHash,
                                    user_calendar_tokens::Column::TokenEnc,
                                    user_calendar_tokens::Column::UpdatedAt,
                                ])
                                .to_owned(),
                        )
                        .exec_without_returning(tx)
                        .await?;
                    record_audit_tx(
                        tx,
                        Some(&uid_str),
                        "calendar.feed_token_rotated",
                        None,
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        None,
                    )
                    .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await?;

        Ok(raw_token)
    }

    /// Verifies a per-user calendar iCal feed token on `ReadDb`, rejecting tokens belonging to
    /// disabled users or users who no longer hold `calendar.view` (`F-09`).
    pub async fn verify_user_calendar_feed_token(
        &self,
        candidate: &str,
    ) -> Result<Option<UserId>, CoreError> {
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let token_hash = crate::crypto::sha256_hex(trimmed);
        let conn = self.db.read().conn();
        let Some(row) = user_calendar_tokens::Entity::find()
            .filter(user_calendar_tokens::Column::TokenHash.eq(&token_hash))
            .one(conn)
            .await?
        else {
            return Ok(None);
        };
        let Some(user) = users::Entity::find_by_id(&row.user_id).one(conn).await? else {
            return Ok(None);
        };
        if user.disabled {
            return Ok(None);
        }
        let principal = load_principal_conn(conn, &user).await?;
        if !principal.has_permission("calendar.view") {
            return Ok(None);
        }
        Ok(Some(principal.user_id))
    }

    /// Strictly read-only constant-time verification of a legacy instance calendar iCal feed token.
    pub async fn verify_calendar_feed_token(&self, candidate: &str) -> Result<bool, CoreError> {
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        let Some(stored) = self.get_calendar_feed_token().await? else {
            return Ok(false);
        };
        Ok(constant_time_eq_secret(&stored, trimmed))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use marquee_db::entities::settings as settings_entity;
    use sea_orm::EntityTrait;
    use tempfile::TempDir;

    use super::*;
    use crate::crypto::SecretKey;

    #[tokio::test]
    async fn calendar_feed_token_is_encrypted_idempotent_verifiable_and_rotatable() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("calendar_token.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let key = Arc::new(SecretKey::ephemeral_for_tests());
        let cfg = ConfigStore::new(pools.clone(), key);
        let svc = AuthService::new(pools.clone()).with_config_store(cfg);

        assert!(svc.get_calendar_feed_token().await.unwrap().is_none());
        assert!(!svc.verify_calendar_feed_token("anything").await.unwrap());

        let tok1 = svc.get_or_create_calendar_feed_token().await.unwrap();
        assert!(tok1.starts_with("mqc_"));
        assert_eq!(svc.get_or_create_calendar_feed_token().await.unwrap(), tok1);

        // Verify stored encrypted in settings table (never plaintext)
        let row = settings_entity::Entity::find_by_id(CONFIG_KEY_CALENDAR_FEED_TOKEN)
            .one(pools.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert!(row.encrypted);
        assert_ne!(row.value_text, tok1);

        assert!(svc.verify_calendar_feed_token(&tok1).await.unwrap());
        assert!(!svc.verify_calendar_feed_token("mqc_wrong").await.unwrap());

        let tok2 = svc.rotate_calendar_feed_token().await.unwrap();
        assert_ne!(tok1, tok2);
        assert!(!svc.verify_calendar_feed_token(&tok1).await.unwrap());
        assert!(svc.verify_calendar_feed_token(&tok2).await.unwrap());
    }
}
