//! Per-user Trakt OAuth Device Flow linking (`user_watchlist_links`) and watchlist sync + auto-request job handler.
//!
//! Owns Device Code start/poll, encrypted `TraktOAuthToken` storage and 24-hour refresh/rotation
//! in sidecar-owned `user_watchlist_links` (never Core `user_identities`), `/sync/last_activities`
//! short-circuiting, TMDB poster enrichment (never hotlinking Trakt CDN), and delegation to the
//! unified `watchlist::auto_request` engine.
//! Does *not* own Plex (`plex_sync`), MDBList (`mdblist_sync`), or admin Import Lists (`import_lists`).
//! Invariants: all Trakt/TMDB HTTP calls run outside DB write transactions; duplicate Trakt links
//! across users return `409 Conflict`; disabled users are skipped via Core `IamService`.

use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use marquee_db::entities::{
    media_external_ids, media_items, user_watchlist_items, user_watchlist_links,
};
use marquee_domain::{MediaType, RequestSource, UserId, WatchlistSource};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::{
    TraktApiError, TraktClient, TraktDevicePollResult, TraktItem, TraktOAuthToken,
};
use sea_orm::sea_query::OnConflict;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QuerySelect, Set};
use secrecy::zeroize::Zeroizing;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::WatchlistService;
use super::auto_request::AutoRequestCandidate;
use crate::error::{CoreError, is_unique_violation};
use crate::events::DomainEvent;
use crate::iam::IamService;
use crate::jobs::{JobContext, JobHandler};

pub const JOB_TRAKT_WATCHLIST_SYNC: &str = "trakt_watchlist_sync";
const PROVIDER_TRAKT: &str = "trakt";
const TRAKT_WATCHLIST_PAGE_SIZE: u32 = 100;
const TRAKT_WATCHLIST_MAX_ITEMS: usize = 1_000;
const TRAKT_WATCHLIST_MAX_PAGES: u32 = 10;
const TRAKT_TOKEN_REFRESH_LEEWAY_SECS: i64 = 3_600;
const MAX_POSTER_LOOKUPS_PER_SYNC: usize = 25;
const MAX_IMDB_LOOKUPS_PER_SYNC: usize = 25;

fn trakt_link_token_aad(user_id: UserId) -> String {
    format!("user_watchlist_links:{user_id}:{PROVIDER_TRAKT}:oauth_token")
}

#[derive(Clone)]
pub(super) struct PendingTraktDeviceLink {
    pub user_id: UserId,
    pub device_code: SecretString,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraktAccountLinkStatus {
    pub linked: bool,
    pub username: Option<String>,
    pub token_stale: bool,
    pub auto_request_enabled: bool,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub app_configured: bool,
    pub oauth_configured: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraktDeviceLinkStart {
    pub poll_id: String,
    pub user_code: String,
    pub verification_url: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraktDeviceLinkPollOutcome {
    /// `"pending"`, `"slow_down"`, `"linked"`, `"expired"`, or `"denied"`.
    pub status: String,
    pub link: Option<TraktAccountLinkStatus>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct TraktWatchlistSyncUserResult {
    pub user_id: String,
    pub fetched: usize,
    pub upserted: usize,
    pub removed: usize,
    pub requests_created: usize,
    pub token_stale: bool,
    pub skipped_unchanged: bool,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct TraktWatchlistSyncBatchResult {
    pub users_processed: usize,
    pub users_failed: usize,
    pub total_upserted: usize,
    pub total_requests_created: usize,
    pub results: Vec<TraktWatchlistSyncUserResult>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct TraktLinkMetadata {
    #[serde(default)]
    watchlist_watermark: Option<String>,
}

impl WatchlistService {
    fn encrypt_trakt_token(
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

    fn decrypt_trakt_token(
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
                    device_code: SecretString::from(code.device_code),
                    expires_at,
                },
            )
            .await;
        Ok(TraktDeviceLinkStart {
            poll_id,
            user_code: code.user_code,
            verification_url: code.verification_url,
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

    async fn resolve_or_refresh_trakt_token(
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

    pub async fn sync_all_trakt_watchlists(
        &self,
        cancel: CancellationToken,
    ) -> Result<TraktWatchlistSyncBatchResult, CoreError> {
        let conn = self.db.read().conn();
        let rows = user_watchlist_links::Entity::find()
            .filter(user_watchlist_links::Column::Provider.eq(PROVIDER_TRAKT))
            .all(conn)
            .await?;
        if rows.is_empty() {
            return Ok(TraktWatchlistSyncBatchResult::default());
        }

        let user_ids: Vec<String> = rows.iter().map(|r| r.user_id.clone()).collect();
        let active_user_ids = IamService::filter_active_user_ids_conn(conn, &user_ids).await?;

        let mut batch = TraktWatchlistSyncBatchResult::default();
        for row in rows {
            if cancel.is_cancelled() {
                break;
            }
            if !active_user_ids.contains(&row.user_id) {
                continue;
            }
            let Ok(uid) = UserId::from_str(&row.user_id) else {
                continue;
            };
            batch.users_processed += 1;
            match self
                .sync_trakt_watchlist_for_user(uid, false, cancel.clone())
                .await
            {
                Ok(res) => {
                    batch.total_upserted += res.upserted;
                    batch.total_requests_created += res.requests_created;
                    batch.results.push(res);
                }
                Err(err) => {
                    tracing::warn!(
                        user_id = %uid,
                        error = %redact_secrets_in_text(&err.to_string()),
                        "Trakt watchlist sync failed for user"
                    );
                    batch.users_failed += 1;
                }
            }
        }
        Ok(batch)
    }

    /// Syncs a user's linked Trakt watchlist into `user_watchlist_items` and optionally
    /// creates auto-requests via the unified auto-request engine.
    pub async fn sync_trakt_watchlist_for_user(
        &self,
        user_id: UserId,
        force: bool,
        cancel: CancellationToken,
    ) -> Result<TraktWatchlistSyncUserResult, CoreError> {
        let conn = self.db.read().conn();
        if IamService::load_active_principal_conn(conn, user_id)
            .await?
            .is_none()
        {
            return Ok(TraktWatchlistSyncUserResult {
                user_id: user_id.to_string(),
                ..Default::default()
            });
        }

        let link = user_watchlist_links::Entity::find()
            .filter(user_watchlist_links::Column::UserId.eq(user_id.to_string()))
            .filter(user_watchlist_links::Column::Provider.eq(PROVIDER_TRAKT))
            .one(conn)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Trakt account link not found for user {user_id}"))
            })?;

        let enc = link.api_key_enc.trim();
        if enc.is_empty() {
            return Err(CoreError::validation(
                "Trakt account is not linked for this user",
                None::<&str>,
            ));
        }

        let client = self.settings.trakt_client().await?;
        let stored_token = self.decrypt_trakt_token(user_id, enc)?;
        let Some(mut active_token) = self
            .resolve_or_refresh_trakt_token(&client, link.id, user_id, stored_token, false)
            .await?
        else {
            return Ok(TraktWatchlistSyncUserResult {
                user_id: user_id.to_string(),
                token_stale: true,
                ..Default::default()
            });
        };

        let saved_meta: TraktLinkMetadata = link
            .metadata_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();

        // Check /sync/last_activities to skip redundant full fetches on scheduled runs.
        let mut latest_watermark: Option<String> = None;
        match client.get_last_activities(&active_token.access_token).await {
            Ok(act) => {
                let wm = act.watchlist_watermark();
                if !force
                    && link.last_synced_at.is_some()
                    && saved_meta.watchlist_watermark.as_deref() == Some(wm.as_str())
                {
                    self.mark_trakt_synced(link.id, Some(wm)).await;
                    return Ok(TraktWatchlistSyncUserResult {
                        user_id: user_id.to_string(),
                        skipped_unchanged: true,
                        ..Default::default()
                    });
                }
                latest_watermark = Some(wm);
            }
            Err(err)
                if err
                    .downcast_ref::<TraktApiError>()
                    .is_some_and(TraktApiError::is_unauthorized) =>
            {
                let Some(refreshed) = self
                    .resolve_or_refresh_trakt_token(
                        &client,
                        link.id,
                        user_id,
                        active_token,
                        true,
                    )
                    .await?
                else {
                    return Ok(TraktWatchlistSyncUserResult {
                        user_id: user_id.to_string(),
                        token_stale: true,
                        ..Default::default()
                    });
                };
                active_token = refreshed;
                if let Ok(act) = client.get_last_activities(&active_token.access_token).await {
                    latest_watermark = Some(act.watchlist_watermark());
                }
            }
            Err(err) => {
                tracing::debug!(
                    user_id = %user_id,
                    error = %redact_secrets_in_text(&err.to_string()),
                    "Trakt last_activities check failed; proceeding with full watchlist fetch"
                );
            }
        }

        let mut all_items: Vec<TraktItem> = Vec::new();
        let mut page = 1u32;
        let mut exhausted = false;
        let mut retried_after_refresh = false;

        while page <= TRAKT_WATCHLIST_MAX_PAGES {
            if cancel.is_cancelled() {
                break;
            }
            match client
                .fetch_sync_watchlist(&active_token.access_token, None, page, TRAKT_WATCHLIST_PAGE_SIZE)
                .await
            {
                Ok(resp) => {
                    if resp.raw_count == 0 {
                        exhausted = true;
                        break;
                    }
                    all_items.extend(resp.items);
                    if resp.page_count.is_some_and(|pc| page >= pc)
                        || (resp.raw_count as u32) < TRAKT_WATCHLIST_PAGE_SIZE
                    {
                        exhausted = true;
                        break;
                    }
                    if all_items.len() >= TRAKT_WATCHLIST_MAX_ITEMS {
                        break;
                    }
                    page += 1;
                }
                Err(err)
                    if !retried_after_refresh
                        && err
                            .downcast_ref::<TraktApiError>()
                            .is_some_and(TraktApiError::is_unauthorized) =>
                {
                    retried_after_refresh = true;
                    let Some(refreshed) = self
                        .resolve_or_refresh_trakt_token(
                            &client,
                            link.id,
                            user_id,
                            active_token,
                            true,
                        )
                        .await?
                    else {
                        return Ok(TraktWatchlistSyncUserResult {
                            user_id: user_id.to_string(),
                            token_stale: true,
                            ..Default::default()
                        });
                    };
                    active_token = refreshed;
                }
                Err(err) => {
                    if err
                        .downcast_ref::<TraktApiError>()
                        .is_some_and(TraktApiError::is_unauthorized)
                    {
                        self.mark_trakt_token_stale(link.id, true).await;
                        return Ok(TraktWatchlistSyncUserResult {
                            user_id: user_id.to_string(),
                            token_stale: true,
                            ..Default::default()
                        });
                    }
                    return Err(CoreError::External(redact_secrets_in_text(
                        &err.to_string(),
                    )));
                }
            }
        }

        if cancel.is_cancelled() {
            return Ok(TraktWatchlistSyncUserResult {
                user_id: user_id.to_string(),
                fetched: all_items.len(),
                truncated: true,
                ..Default::default()
            });
        }

        let truncated = !exhausted;
        if truncated {
            tracing::warn!(
                user_id = %user_id,
                fetched = all_items.len(),
                "Skipping Trakt watchlist pruning and watermark advancement because sync was truncated"
            );
        }

        // Pre-load known local posters (catalog + existing watchlist rows) only for fetched TMDB IDs.
        let fetched_tmdb_ids: Vec<i32> = all_items
            .iter()
            .filter_map(|i| i.tmdb_id.filter(|&id| id > 0))
            .collect();
        let known_posters = self
            .load_known_posters_for_user(user_id, &fetched_tmdb_ids)
            .await?;
        let tmdb_client = self.settings.tmdb_client().await.ok();
        let mut imdb_lookups = 0usize;
        let mut poster_lookups = 0usize;

        let now = Utc::now().fixed_offset();
        let mut resolved = Vec::new();
        let mut current_keys: HashSet<(String, i32)> = HashSet::new();
        for item in &all_items {
            if cancel.is_cancelled() {
                return Ok(TraktWatchlistSyncUserResult {
                    user_id: user_id.to_string(),
                    fetched: all_items.len(),
                    truncated: true,
                    ..Default::default()
                });
            }
            let mut tmdb_id = item.tmdb_id.filter(|&id| id > 0);
            let mut poster_url: Option<String> = None;
            if tmdb_id.is_none()
                && let Some(ref imdb) = item.imdb_id
                && imdb_lookups < MAX_IMDB_LOOKUPS_PER_SYNC
                && let Some(ref tmdb) = tmdb_client
            {
                imdb_lookups += 1;
                let found = match item.media_type {
                    MediaType::Movie => tmdb.find_movie_by_imdb_id(imdb).await.ok().flatten(),
                    MediaType::Series | MediaType::Anime => {
                        tmdb.find_tv_by_imdb_id(imdb).await.ok().flatten()
                    }
                };
                if let Some(first) = found {
                    tmdb_id = Some(first.tmdb_id);
                    poster_url = crate::sanitize_poster_url(first.poster_url.as_deref());
                }
            }
            let Some(tmdb_id) = tmdb_id else {
                continue;
            };
            let mt_str = item.media_type.as_str().to_string();
            if !current_keys.insert((mt_str.clone(), tmdb_id)) {
                continue;
            }
            if poster_url.is_none() {
                poster_url = known_posters.get(&(item.media_type, tmdb_id)).cloned();
            }
            if poster_url.is_none()
                && poster_lookups < MAX_POSTER_LOOKUPS_PER_SYNC
                && let Some(ref tmdb) = tmdb_client
            {
                poster_lookups += 1;
                let fetched_poster = match item.media_type {
                    MediaType::Movie => tmdb
                        .movie_details(tmdb_id)
                        .await
                        .ok()
                        .and_then(|d| d.poster_url),
                    MediaType::Series | MediaType::Anime => tmdb
                        .tv_details(tmdb_id)
                        .await
                        .ok()
                        .and_then(|d| d.poster_url),
                };
                poster_url = crate::sanitize_poster_url(fetched_poster.as_deref());
            }
            resolved.push((mt_str, item.media_type, tmdb_id, item, poster_url));
        }

        let upserted = resolved.len();
        let current_keys_clone = current_keys.clone();
        let models: Vec<user_watchlist_items::ActiveModel> = resolved
            .iter()
            .map(|(mt_str, _, tmdb_id, item, poster_url)| user_watchlist_items::ActiveModel {
                user_id: Set(user_id.to_string()),
                media_type: Set(mt_str.clone()),
                tmdb_id: Set(*tmdb_id),
                tvdb_id: Set(item.tvdb_id),
                imdb_id: Set(item.imdb_id.clone()),
                title: Set(item.title.chars().take(500).collect()),
                year: Set(item.year),
                poster_url: Set(poster_url.clone()),
                source: Set(WatchlistSource::Trakt.as_str().to_string()),
                external_rating_key: Set(item.trakt_id.map(|id| id.to_string())),
                added_at: Set(now),
                synced_at: Set(Some(now)),
                ..Default::default()
            })
            .collect();

        let link_id = link.id;
        let commit_res = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    // Re-verify link still exists so an unlink racing with HTTP sync cannot leave
                    // ghost Trakt watchlist rows behind.
                    if user_watchlist_links::Entity::find_by_id(link_id)
                        .one(tx)
                        .await?
                        .is_none()
                    {
                        return Ok::<Option<usize>, CoreError>(None);
                    }
                    let mut rm_count = 0usize;
                    if !truncated {
                        let existing = user_watchlist_items::Entity::find()
                            .filter(user_watchlist_items::Column::UserId.eq(user_id.to_string()))
                            .filter(
                                user_watchlist_items::Column::Source
                                    .eq(WatchlistSource::Trakt.as_str()),
                            )
                            .all(tx)
                            .await?;
                        for row in existing {
                            if !current_keys_clone.contains(&(row.media_type.clone(), row.tmdb_id))
                            {
                                user_watchlist_items::Entity::delete_by_id(row.id)
                                    .exec(tx)
                                    .await?;
                                rm_count += 1;
                            }
                        }
                    }
                    for am in models {
                        user_watchlist_items::Entity::insert(am)
                            .on_conflict(
                                OnConflict::columns([
                                    user_watchlist_items::Column::UserId,
                                    user_watchlist_items::Column::MediaType,
                                    user_watchlist_items::Column::TmdbId,
                                    user_watchlist_items::Column::Source,
                                ])
                                .update_columns([
                                    user_watchlist_items::Column::Title,
                                    user_watchlist_items::Column::Year,
                                    user_watchlist_items::Column::PosterUrl,
                                    user_watchlist_items::Column::TvdbId,
                                    user_watchlist_items::Column::ImdbId,
                                    user_watchlist_items::Column::ExternalRatingKey,
                                    user_watchlist_items::Column::SyncedAt,
                                ])
                                .to_owned(),
                            )
                            .exec(tx)
                            .await?;
                    }
                    Ok::<Option<usize>, CoreError>(Some(rm_count))
                })
            })
            .await?;

        let Some(removed) = commit_res else {
            return Ok(TraktWatchlistSyncUserResult {
                user_id: user_id.to_string(),
                fetched: all_items.len(),
                ..Default::default()
            });
        };

        // Never advance watermark on a truncated sync so unfetched pages aren't skipped forever.
        let watermark_to_save = (!truncated).then_some(latest_watermark).flatten();
        self.mark_trakt_synced(link.id, watermark_to_save).await;

        let auto_request_enabled = link.auto_request_enabled;
        let candidates: Vec<AutoRequestCandidate> = resolved
            .into_iter()
            .map(|(_, mt, tmdb_id, item, poster_url)| AutoRequestCandidate {
                media_type: mt,
                tmdb_id,
                tvdb_id: item.tvdb_id,
                imdb_id: item.imdb_id.clone(),
                title: item.title.clone(),
                year: item.year,
                poster_url,
            })
            .collect();
        let requests_created = self
            .process_auto_requests(
                user_id,
                &candidates,
                auto_request_enabled,
                auto_request_enabled,
                RequestSource::TraktWatchlist,
                Some("Auto-requested from Trakt Watchlist"),
                &cancel,
            )
            .await;

        self.events.publish(DomainEvent::WatchlistUpdated { user_id });
        Ok(TraktWatchlistSyncUserResult {
            user_id: user_id.to_string(),
            fetched: all_items.len(),
            upserted,
            removed,
            requests_created,
            token_stale: false,
            skipped_unchanged: false,
            truncated,
        })
    }

    async fn load_known_posters_for_user(
        &self,
        user_id: UserId,
        tmdb_ids: &[i32],
    ) -> Result<HashMap<(MediaType, i32), String>, CoreError> {
        let conn = self.db.read().conn();
        let mut map = HashMap::new();

        // 1. Existing watchlist posters for this user.
        let wl_rows = user_watchlist_items::Entity::find()
            .filter(user_watchlist_items::Column::UserId.eq(user_id.to_string()))
            .filter(user_watchlist_items::Column::PosterUrl.is_not_null())
            .all(conn)
            .await?;
        for row in wl_rows {
            if let (Ok(mt), Some(url)) = (MediaType::from_str(&row.media_type), row.poster_url)
                && let Some(clean) = crate::sanitize_poster_url(Some(&url))
            {
                map.insert((mt, row.tmdb_id), clean);
            }
        }

        // 2. Local catalog posters keyed strictly by the fetched TMDB IDs (chunked IN queries).
        let unique_ext_ids: Vec<String> = tmdb_ids
            .iter()
            .copied()
            .collect::<HashSet<i32>>()
            .into_iter()
            .map(|id| id.to_string())
            .collect();
        let mut ext_rows = Vec::new();
        for chunk in unique_ext_ids.chunks(500) {
            let rows = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.is_in(["tmdb_movie", "tmdb_tv"]))
                .filter(media_external_ids::Column::ExternalId.is_in(chunk.iter().cloned()))
                .all(conn)
                .await?;
            ext_rows.extend(rows);
        }
        if !ext_rows.is_empty() {
            let media_ids: Vec<i64> = ext_rows
                .iter()
                .map(|e| e.media_item_id)
                .collect::<HashSet<i64>>()
                .into_iter()
                .collect();
            let mut item_posters: HashMap<i64, String> = HashMap::new();
            for chunk in media_ids.chunks(500) {
                let rows: Vec<(i64, Option<String>)> = media_items::Entity::find()
                    .select_only()
                    .column(media_items::Column::Id)
                    .column(media_items::Column::PosterUrl)
                    .filter(media_items::Column::Id.is_in(chunk.iter().copied()))
                    .filter(media_items::Column::PosterUrl.is_not_null())
                    .into_tuple()
                    .all(conn)
                    .await?;
                for (id, poster_opt) in rows {
                    if let Some(clean) = crate::sanitize_poster_url(poster_opt.as_deref()) {
                        item_posters.insert(id, clean);
                    }
                }
            }
            for ext in ext_rows {
                if let (Ok(tid), Some(poster)) = (
                    ext.external_id.trim().parse::<i32>(),
                    item_posters.get(&ext.media_item_id),
                ) {
                    if ext.provider == "tmdb_movie" {
                        map.entry((MediaType::Movie, tid))
                            .or_insert_with(|| poster.clone());
                    } else {
                        map.entry((MediaType::Series, tid))
                            .or_insert_with(|| poster.clone());
                        map.entry((MediaType::Anime, tid))
                            .or_insert_with(|| poster.clone());
                    }
                }
            }
        }
        Ok(map)
    }

    async fn mark_trakt_token_stale_if_unchanged(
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

    async fn mark_trakt_token_stale(&self, link_id: i64, stale: bool) {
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

    async fn mark_trakt_synced(&self, link_id: i64, watermark: Option<String>) {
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

pub struct TraktWatchlistSyncJobHandler;

#[async_trait]
impl JobHandler for TraktWatchlistSyncJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        if let Some(uid_str) = ctx.payload.get("user_id").and_then(Value::as_str) {
            let uid = UserId::from_str(uid_str).map_err(|e| {
                anyhow::anyhow!("Invalid user_id in trakt_watchlist_sync payload: {e}")
            })?;
            let force = ctx
                .payload
                .get("force")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let res = ctx
                .runtime
                .watchlist
                .sync_trakt_watchlist_for_user(uid, force, ctx.cancel.clone())
                .await?;
            return Ok(Some(serde_json::to_value(res)?));
        }

        let batch = ctx
            .runtime
            .watchlist
            .sync_all_trakt_watchlists(ctx.cancel.clone())
            .await?;
        Ok(Some(json!({
            "users_processed": batch.users_processed,
            "users_failed": batch.users_failed,
            "total_upserted": batch.total_upserted,
            "total_requests_created": batch.total_requests_created,
        })))
    }
}
