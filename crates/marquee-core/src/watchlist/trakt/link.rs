//! Personal Trakt Watchlist OAuth Device Code linking, status, preferences, and token refresh.
//!
//! Owns `get_trakt_link_status`, `start_trakt_device_link`, `poll_trakt_device_link`,
//! `update_trakt_auto_request`, `unlink_trakt_account`, and serialized token refresh/rotation.
//! Does *not* own watchlist item synchronization (`watchlist::trakt::sync`).
//! Invariant: all Trakt HTTP calls run outside DB write transactions; refresh-token rotation is
//! serialized per user via `trakt_refresh_locks` and stale marking verifies the token inside `write_tx`.

use std::sync::Arc;

use chrono::Utc;
use marquee_db::entities::{user_watchlist_items, user_watchlist_links};
use marquee_domain::{UserId, WatchlistSource};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::{TraktApiError, TraktClient, TraktDevicePollResult, TraktOAuthToken};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use secrecy::zeroize::Zeroizing;
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;

use super::{
    PROVIDER_TRAKT, PendingTraktDeviceLink, TRAKT_TOKEN_REFRESH_LEEWAY_SECS,
    TraktAccountLinkStatus, TraktDeviceLinkPollOutcome, TraktDeviceLinkStart, TraktLinkMetadata,
    trakt_link_token_aad,
};
use crate::error::{CoreError, is_unique_violation};
use crate::events::DomainEvent;
use crate::watchlist::WatchlistService;

impl WatchlistService {
    pub(super) fn encrypt_trakt_token(
        &self,
        user_id: UserId,
        token: &TraktOAuthToken,
    ) -> Result<String, CoreError> {
        let json = Zeroizing::new(serde_json::to_string(token).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("Serialize Trakt token failed: {e}"))
        })?);
        let aad = trakt_link_token_aad(user_id);
        self.secret_key
            .encrypt_with_aad(&json, aad.as_bytes())
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Encrypt Trakt token failed: {e}")))
    }

    pub(super) fn decrypt_trakt_token(
        &self,
        user_id: UserId,
        ciphertext: &str,
    ) -> Result<TraktOAuthToken, CoreError> {
        let aad = trakt_link_token_aad(user_id);
        let plain = self
            .secret_key
            .decrypt_with_aad(ciphertext, aad.as_bytes())
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Decrypt Trakt token failed: {e}")))?;
        serde_json::from_str(plain.expose_secret())
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Parse Trakt token failed: {e}")))
    }

    pub async fn get_trakt_link_status(
        &self,
        user_id: UserId,
    ) -> Result<TraktAccountLinkStatus, CoreError> {
        let meta = self.settings.get_metadata().await?;
        let app_configured = !meta.settings.trakt_client_id.trim().is_empty();
        let oauth_configured = app_configured && meta.has_trakt_client_secret;

        let conn = self.db.read().conn();
        let row = user_watchlist_links::Entity::find()
            .filter(user_watchlist_links::Column::UserId.eq(user_id.to_string()))
            .filter(user_watchlist_links::Column::Provider.eq(PROVIDER_TRAKT))
            .one(conn)
            .await?;
        let Some(row) = row else {
            return Ok(TraktAccountLinkStatus {
                linked: false,
                username: None,
                token_stale: false,
                auto_request_enabled: false,
                last_synced_at: None,
                app_configured,
                oauth_configured,
            });
        };
        Ok(TraktAccountLinkStatus {
            linked: !row.api_key_enc.trim().is_empty(),
            username: row.external_username,
            token_stale: row.token_stale,
            auto_request_enabled: row.auto_request_enabled,
            last_synced_at: row.last_synced_at.map(|t| t.with_timezone(&Utc)),
            app_configured,
            oauth_configured,
        })
    }

    pub async fn start_trakt_device_link(
        &self,
        user_id: UserId,
    ) -> Result<TraktDeviceLinkStart, CoreError> {
        let client = self.settings.trakt_client().await?;
        if !client.has_client_secret() {
            return Err(CoreError::validation(
                "Trakt Client Secret must be configured in Settings → Metadata to link Trakt accounts",
                Some("trakt_client_secret"),
            ));
        }
        let code = client
            .start_device_auth()
            .await
            .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
        let poll_id = Uuid::new_v4().to_string();
        let expires_at = Utc::now() + chrono::Duration::seconds(code.expires_in as i64);
        self.trakt_pending_codes
            .insert(
                poll_id.clone(),
                PendingTraktDeviceLink {
                    user_id,
                    device_code: SecretString::from(code.device_code.clone()),
                    expires_at,
                },
            )
            .await;
        Ok(TraktDeviceLinkStart {
            poll_id,
            user_code: code.user_code.clone(),
            verification_url: code.verification_url.clone(),
            expires_in: code.expires_in,
            interval: code.interval,
        })
    }

    pub async fn poll_trakt_device_link(
        &self,
        user_id: UserId,
        poll_id: &str,
    ) -> Result<TraktDeviceLinkPollOutcome, CoreError> {
        let clean_id = poll_id.trim();
        if clean_id.is_empty() {
            return Err(CoreError::validation("poll_id is required", Some("poll_id")));
        }
        let Some(pending) = self.trakt_pending_codes.get(clean_id).await else {
            return Ok(TraktDeviceLinkPollOutcome {
                status: "expired".to_string(),
                link: None,
            });
        };
        if pending.user_id != user_id {
            return Err(CoreError::Forbidden(
                "Trakt activation code belongs to another user".to_string(),
            ));
        }
        if Utc::now() >= pending.expires_at {
            self.trakt_pending_codes.invalidate(clean_id).await;
            return Ok(TraktDeviceLinkPollOutcome {
                status: "expired".to_string(),
                link: None,
            });
        }

        let client = self.settings.trakt_client().await?;
        let poll = client
            .poll_device_token(pending.device_code.expose_secret())
            .await
            .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;

        let token = match poll {
            TraktDevicePollResult::Pending => {
                return Ok(TraktDeviceLinkPollOutcome {
                    status: "pending".to_string(),
                    link: None,
                });
            }
            TraktDevicePollResult::SlowDown => {
                return Ok(TraktDeviceLinkPollOutcome {
                    status: "slow_down".to_string(),
                    link: None,
                });
            }
            TraktDevicePollResult::Expired
            | TraktDevicePollResult::NotFound
            | TraktDevicePollResult::AlreadyUsed => {
                self.trakt_pending_codes.invalidate(clean_id).await;
                return Ok(TraktDeviceLinkPollOutcome {
                    status: "expired".to_string(),
                    link: None,
                });
            }
            TraktDevicePollResult::Denied => {
                self.trakt_pending_codes.invalidate(clean_id).await;
                return Ok(TraktDeviceLinkPollOutcome {
                    status: "denied".to_string(),
                    link: None,
                });
            }
            TraktDevicePollResult::Authorized(tok) => {
                self.trakt_pending_codes.invalidate(clean_id).await;
                tok
            }
        };

        let profile = client
            .get_user_settings(&token.access_token)
            .await
            .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
        let subject = profile.slug.trim().to_string();
        if subject.is_empty() {
            return Err(CoreError::External(
                "Trakt profile response was missing a valid user slug".to_string(),
            ));
        }
        let username =
            (!profile.username.trim().is_empty()).then(|| profile.username.trim().to_string());
        let enc = self.encrypt_trakt_token(user_id, &token)?;
        let now = Utc::now().fixed_offset();
        let uid_str = user_id.to_string();

        self.db
            .write_tx(|tx| {
                let uid_str = uid_str.clone();
                let subject = subject.clone();
                let enc = enc.clone();
                let username = username.clone();
                Box::pin(async move {
                    let conflict = user_watchlist_links::Entity::find()
                        .filter(user_watchlist_links::Column::Provider.eq(PROVIDER_TRAKT))
                        .filter(user_watchlist_links::Column::ExternalSubject.eq(&subject))
                        .filter(user_watchlist_links::Column::UserId.ne(&uid_str))
                        .one(tx)
                        .await?;
                    if conflict.is_some() {
                        return Err(CoreError::Conflict(
                            "This Trakt account is already linked to another user".to_string(),
                        ));
                    }

                    let existing = user_watchlist_links::Entity::find()
                        .filter(user_watchlist_links::Column::UserId.eq(&uid_str))
                        .filter(user_watchlist_links::Column::Provider.eq(PROVIDER_TRAKT))
                        .one(tx)
                        .await?;
                    let res = match existing {
                        Some(row) => {
                            let account_changed = row.external_subject != subject;
                            let mut am: user_watchlist_links::ActiveModel = row.into();
                            am.external_subject = Set(subject);
                            if username.is_some() {
                                am.external_username = Set(username);
                            }
                            am.api_key_enc = Set(enc);
                            am.token_stale = Set(false);
                            am.metadata_json = Set(None);
                            am.last_synced_at = Set(None);
                            am.token_updated_at = Set(Some(now));
                            am.updated_at = Set(now);
                            let upd = am.update(tx).await.map(|_| ());
                            if upd.is_ok() && account_changed {
                                user_watchlist_items::Entity::delete_many()
                                    .filter(user_watchlist_items::Column::UserId.eq(&uid_str))
                                    .filter(
                                        user_watchlist_items::Column::Source
                                            .eq(WatchlistSource::Trakt.as_str()),
                                    )
                                    .exec(tx)
                                    .await?;
                            }
                            upd
                        }
                        None => {
                            let am = user_watchlist_links::ActiveModel {
                                user_id: Set(uid_str),
                                provider: Set(PROVIDER_TRAKT.to_string()),
                                external_subject: Set(subject),
                                external_username: Set(username),
                                api_key_enc: Set(enc),
                                auto_request_enabled: Set(false),
                                token_stale: Set(false),
                                metadata_json: Set(None),
                                token_updated_at: Set(Some(now)),
                                last_synced_at: Set(None),
                                created_at: Set(now),
                                updated_at: Set(now),
                                ..Default::default()
                            };
                            am.insert(tx).await.map(|_| ())
                        }
                    };
                    res.map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(
                                "This Trakt account is already linked to another user".to_string(),
                            )
                        } else {
                            CoreError::from(e)
                        }
                    })
                })
            })
            .await?;

        let link = self.get_trakt_link_status(user_id).await?;
        Ok(TraktDeviceLinkPollOutcome {
            status: "linked".to_string(),
            link: Some(link),
        })
    }

    pub async fn update_trakt_auto_request(
        &self,
        user_id: UserId,
        auto_request_enabled: bool,
    ) -> Result<TraktAccountLinkStatus, CoreError> {
        let now = Utc::now().fixed_offset();
        let found = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let Some(row) = user_watchlist_links::Entity::find()
                        .filter(user_watchlist_links::Column::UserId.eq(user_id.to_string()))
                        .filter(user_watchlist_links::Column::Provider.eq(PROVIDER_TRAKT))
                        .one(tx)
                        .await?
                    else {
                        return Ok::<bool, CoreError>(false);
                    };
                    let enabling_auto_request = !row.auto_request_enabled && auto_request_enabled;
                    let mut am: user_watchlist_links::ActiveModel = row.into();
                    am.auto_request_enabled = Set(auto_request_enabled);
                    if enabling_auto_request {
                        // Clear cached watchlist watermark so the next scheduled sync evaluates
                        // existing watchlist entries against auto-request rules.
                        am.metadata_json = Set(None);
                    }
                    am.updated_at = Set(now);
                    am.update(tx).await?;
                    Ok(true)
                })
            })
            .await?;
        if !found {
            return Err(CoreError::NotFound(format!(
                "Trakt account link not found for user {user_id}"
            )));
        }
        self.get_trakt_link_status(user_id).await
    }

    pub async fn unlink_trakt_account(&self, user_id: UserId) -> Result<(), CoreError> {
        // Best-effort token revocation outside DB write transaction.
        let existing_token = {
            let conn = self.db.read().conn();
            user_watchlist_links::Entity::find()
                .filter(user_watchlist_links::Column::UserId.eq(user_id.to_string()))
                .filter(user_watchlist_links::Column::Provider.eq(PROVIDER_TRAKT))
                .one(conn)
                .await?
                .and_then(|row| self.decrypt_trakt_token(user_id, row.api_key_enc.trim()).ok())
        };
        if let Some(tok) = existing_token
            && let Ok(client) = self.settings.trakt_client().await
        {
            let token_to_revoke = if !tok.refresh_token.trim().is_empty() {
                tok.refresh_token.as_str()
            } else {
                tok.access_token.as_str()
            };
            let _ = client.revoke_token(token_to_revoke).await;
        }

        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    user_watchlist_links::Entity::delete_many()
                        .filter(user_watchlist_links::Column::UserId.eq(user_id.to_string()))
                        .filter(user_watchlist_links::Column::Provider.eq(PROVIDER_TRAKT))
                        .exec(tx)
                        .await?;
                    user_watchlist_items::Entity::delete_many()
                        .filter(user_watchlist_items::Column::UserId.eq(user_id.to_string()))
                        .filter(
                            user_watchlist_items::Column::Source
                                .eq(WatchlistSource::Trakt.as_str()),
                        )
                        .exec(tx)
                        .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await?;
        self.events.publish(DomainEvent::WatchlistUpdated { user_id });
        Ok(())
    }

    pub(super) async fn resolve_or_refresh_trakt_token(
        &self,
        client: &TraktClient,
        link_id: i64,
        user_id: UserId,
        current: TraktOAuthToken,
        force_refresh: bool,
    ) -> Result<Option<TraktOAuthToken>, CoreError> {
        if !force_refresh && !current.needs_refresh(TRAKT_TOKEN_REFRESH_LEEWAY_SECS) {
            return Ok(Some(current));
        }

        // Single-flight per-link refresh guard: Trakt refresh tokens are single-use, so concurrent
        // scheduled + manual syncs must serialize and re-check DB before refreshing.
        let lock = self
            .trakt_refresh_locks
            .get_with(link_id, async { Arc::new(tokio::sync::Mutex::new(())) })
            .await;
        let _guard = lock.lock().await;

        let latest = {
            let conn = self.db.read().conn();
            let Some(row) = user_watchlist_links::Entity::find_by_id(link_id)
                .one(conn)
                .await?
            else {
                return Ok(None);
            };
            if row.api_key_enc.trim().is_empty() {
                return Ok(None);
            }
            self.decrypt_trakt_token(user_id, row.api_key_enc.trim())?
        };
        if latest.refresh_token != current.refresh_token
            || latest.access_token != current.access_token
        {
            if !latest.needs_refresh(TRAKT_TOKEN_REFRESH_LEEWAY_SECS) {
                return Ok(Some(latest));
            }
        } else if !force_refresh && !latest.needs_refresh(TRAKT_TOKEN_REFRESH_LEEWAY_SECS) {
            return Ok(Some(latest));
        }

        let failed_refresh_token = latest.refresh_token.clone();
        match client.refresh_access_token(&latest.refresh_token).await {
            Ok(refreshed) => {
                let enc = self.encrypt_trakt_token(user_id, &refreshed)?;
                let now = Utc::now().fixed_offset();
                self.db
                    .write_tx_retry(|tx| {
                        let enc = enc.clone();
                        Box::pin(async move {
                            if let Some(row) = user_watchlist_links::Entity::find_by_id(link_id)
                                .one(tx)
                                .await?
                            {
                                let mut am: user_watchlist_links::ActiveModel = row.into();
                                am.api_key_enc = Set(enc);
                                am.token_stale = Set(false);
                                am.token_updated_at = Set(Some(now));
                                am.updated_at = Set(now);
                                am.update(tx).await?;
                            }
                            Ok::<(), CoreError>(())
                        })
                    })
                    .await?;
                Ok(Some(refreshed))
            }
            Err(err) => {
                if err
                    .downcast_ref::<TraktApiError>()
                    .is_some_and(TraktApiError::is_unauthorized)
                {
                    // Atomically verify inside `write_tx` that no other writer rotated/re-linked
                    // the token while we were refreshing before flagging `token_stale = true`.
                    self.mark_trakt_token_stale_if_unchanged(
                        link_id,
                        user_id,
                        &failed_refresh_token,
                    )
                    .await;
                    return Ok(None);
                }
                Err(CoreError::External(redact_secrets_in_text(
                    &err.to_string(),
                )))
            }
        }
    }


    pub(super) async fn mark_trakt_token_stale_if_unchanged(
        &self,
        link_id: i64,
        user_id: UserId,
        expected_refresh_token: &str,
    ) {
        let now = Utc::now().fixed_offset();
        let secret_key = self.secret_key.clone();
        let expected = expected_refresh_token.to_string();
        let _ = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    if let Some(row) = user_watchlist_links::Entity::find_by_id(link_id)
                        .one(tx)
                        .await?
                    {
                        let aad = trakt_link_token_aad(user_id);
                        let matches_failed = secret_key
                            .decrypt_with_aad(row.api_key_enc.trim(), aad.as_bytes())
                            .ok()
                            .and_then(|plain| {
                                serde_json::from_str::<TraktOAuthToken>(plain.expose_secret()).ok()
                            })
                            .is_some_and(|t| t.refresh_token == expected);
                        if matches_failed {
                            let mut am: user_watchlist_links::ActiveModel = row.into();
                            am.token_stale = Set(true);
                            am.updated_at = Set(now);
                            am.update(tx).await?;
                        }
                    }
                    Ok::<(), CoreError>(())
                })
            })
            .await;
    }

    pub(super) async fn mark_trakt_token_stale(&self, link_id: i64, stale: bool) {
        let now = Utc::now().fixed_offset();
        let _ = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    if let Some(row) = user_watchlist_links::Entity::find_by_id(link_id)
                        .one(tx)
                        .await?
                    {
                        let mut am: user_watchlist_links::ActiveModel = row.into();
                        am.token_stale = Set(stale);
                        am.updated_at = Set(now);
                        am.update(tx).await?;
                    }
                    Ok::<(), CoreError>(())
                })
            })
            .await;
    }

    pub(super) async fn mark_trakt_synced(&self, link_id: i64, watermark: Option<String>) {
        let now_fixed = Utc::now().fixed_offset();
        let meta_json = watermark.and_then(|wm| {
            serde_json::to_string(&TraktLinkMetadata {
                watchlist_watermark: Some(wm),
            })
            .ok()
        });
        let _ = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    if let Some(row) = user_watchlist_links::Entity::find_by_id(link_id)
                        .one(tx)
                        .await?
                    {
                        let mut am: user_watchlist_links::ActiveModel = row.into();
                        am.token_stale = Set(false);
                        am.last_synced_at = Set(Some(now_fixed));
                        if let Some(mj) = meta_json {
                            am.metadata_json = Set(Some(mj));
                        }
                        am.updated_at = Set(now_fixed);
                        am.update(tx).await?;
                    }
                    Ok::<(), CoreError>(())
                })
            })
            .await;
    }
}
