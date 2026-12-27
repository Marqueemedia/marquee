//! Per-user MDBList account linking (`user_watchlist_links`) and watchlist sync + auto-request job handler.
//!
//! Owns encrypted MDBList API key storage in sidecar-owned `user_watchlist_links` (never Core
//! `user_identities`), paginated watchlist sync into `user_watchlist_items`, and delegation to
//! the unified `watchlist::auto_request` engine.
//! Does *not* own Plex watchlist sync (`watchlist::plex_sync`) or local bookmark CRUD
//! (`watchlist::service`).
//! Invariants: MDBList HTTP calls run outside DB write transactions; pagination advances by
//! upstream `raw_count` and skips pruning when truncated or cancelled; duplicate MDBList account
//! links across users return `409 Conflict`; disabled users are filtered out via Core
//! `IamService::filter_active_user_ids_conn` before making any upstream calls.

use std::collections::HashSet;
use std::str::FromStr;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use marquee_db::{
    acquire_tx_advisory_locks,
    entities::{user_watchlist_items, user_watchlist_links},
};
use marquee_domain::{RequestSource, UserId, WatchlistSource};
use marquee_integrations::MdbListApiError;
use marquee_integrations::http::redact_secrets_in_text;
use sea_orm::sea_query::OnConflict;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::WatchlistService;
use super::auto_request::AutoRequestCandidate;
use crate::error::{CoreError, is_unique_violation};
use crate::events::DomainEvent;
use crate::iam::IamService;
use crate::jobs::{JobContext, JobHandler};

pub const JOB_MDBLIST_WATCHLIST_SYNC: &str = "mdblist_watchlist_sync";
const PROVIDER_MDBLIST: &str = "mdblist";
const MDBLIST_WATCHLIST_PAGE_SIZE: u32 = 200;
const MDBLIST_WATCHLIST_MAX_ITEMS: usize = 1_000;
const MDBLIST_WATCHLIST_MAX_PAGES: usize = 10;

fn mdblist_link_token_aad(user_id: UserId) -> String {
    format!("user_watchlist_links:{user_id}:{PROVIDER_MDBLIST}:api_key")
}

/// Legacy AAD used prior to migration 0019 when MDBList tokens lived in `user_identities`.
fn legacy_mdblist_identity_token_aad(user_id: UserId) -> String {
    format!("user_identity:{user_id}:mdblist")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MdbListAccountLinkStatus {
    pub linked: bool,
    pub username: Option<String>,
    pub token_stale: bool,
    pub auto_request_enabled: bool,
    pub last_synced_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct MdbListWatchlistSyncUserResult {
    pub user_id: String,
    pub fetched: usize,
    pub upserted: usize,
    pub removed: usize,
    pub requests_created: usize,
    pub token_stale: bool,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct MdbListWatchlistSyncBatchResult {
    pub users_processed: usize,
    pub users_failed: usize,
    pub total_upserted: usize,
    pub total_requests_created: usize,
    pub results: Vec<MdbListWatchlistSyncUserResult>,
}

impl WatchlistService {
    fn decrypt_mdblist_api_key(
        &self,
        user_id: UserId,
        ciphertext: &str,
    ) -> Result<SecretString, CoreError> {
        let primary_aad = mdblist_link_token_aad(user_id);
        if let Ok(plain) = self
            .secret_key
            .decrypt_with_aad(ciphertext, primary_aad.as_bytes())
        {
            return Ok(plain);
        }
        let legacy_aad = legacy_mdblist_identity_token_aad(user_id);
        self.secret_key
            .decrypt_with_aad(ciphertext, legacy_aad.as_bytes())
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Decrypt MDBList key failed: {e}")))
    }

    pub async fn get_mdblist_link_status(
        &self,
        user_id: UserId,
    ) -> Result<MdbListAccountLinkStatus, CoreError> {
        let conn = self.db.read().conn();
        let row = user_watchlist_links::Entity::find()
            .filter(user_watchlist_links::Column::UserId.eq(user_id.to_string()))
            .filter(user_watchlist_links::Column::Provider.eq(PROVIDER_MDBLIST))
            .one(conn)
            .await?;
        let Some(row) = row else {
            return Ok(MdbListAccountLinkStatus {
                linked: false,
                username: None,
                token_stale: false,
                auto_request_enabled: false,
                last_synced_at: None,
            });
        };
        Ok(MdbListAccountLinkStatus {
            linked: !row.api_key_enc.trim().is_empty(),
            username: row.external_username,
            token_stale: row.token_stale,
            auto_request_enabled: row.auto_request_enabled,
            last_synced_at: row.last_synced_at.map(|t| t.with_timezone(&Utc)),
        })
    }

    pub async fn link_mdblist_account(
        &self,
        user_id: UserId,
        api_key: &SecretString,
        auto_request_enabled: Option<bool>,
    ) -> Result<MdbListAccountLinkStatus, CoreError> {
        let clean_key = api_key.expose_secret().trim();
        if clean_key.is_empty() {
            return Err(CoreError::validation(
                "MDBList API key cannot be empty",
                Some("api_key"),
            ));
        }
        if clean_key.len() > 256 || clean_key.chars().any(char::is_control) {
            return Err(CoreError::validation(
                "MDBList API key is invalid",
                Some("api_key"),
            ));
        }

        // Validate key against MDBList /user outside any DB write tx.
        let client = self
            .settings
            .mdblist_client_with_key(Some(clean_key))
            .await?;
        let info = client.get_user_info().await.map_err(|e| {
            if let Some(api_err) = e.downcast_ref::<MdbListApiError>()
                && api_err.is_unauthorized()
            {
                return CoreError::validation(api_err.message.clone(), Some("api_key"));
            }
            CoreError::External(redact_secrets_in_text(&e.to_string()))
        })?;

        let subject = info
            .user_id
            .map(|id| id.to_string())
            .or_else(|| info.username.clone())
            .unwrap_or_else(|| user_id.to_string());
        let aad = mdblist_link_token_aad(user_id);
        let enc = self
            .secret_key
            .encrypt_with_aad(clean_key, aad.as_bytes())
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Encrypt MDBList key failed: {e}")))?;
        let now = Utc::now().fixed_offset();
        let username = info
            .username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let uid_str = user_id.to_string();

        self.db
            .write_tx(|tx| {
                let uid_str = uid_str.clone();
                let subject = subject.clone();
                let enc = enc.clone();
                let username = username.clone();
                Box::pin(async move {
                    let conflict = user_watchlist_links::Entity::find()
                        .filter(user_watchlist_links::Column::Provider.eq(PROVIDER_MDBLIST))
                        .filter(user_watchlist_links::Column::ExternalSubject.eq(&subject))
                        .filter(user_watchlist_links::Column::UserId.ne(&uid_str))
                        .one(tx)
                        .await?;
                    if conflict.is_some() {
                        return Err(CoreError::Conflict(
                            "This MDBList account is already linked to another user".to_string(),
                        ));
                    }

                    let existing = user_watchlist_links::Entity::find()
                        .filter(user_watchlist_links::Column::UserId.eq(&uid_str))
                        .filter(user_watchlist_links::Column::Provider.eq(PROVIDER_MDBLIST))
                        .one(tx)
                        .await?;
                    let res = match existing {
                        Some(row) => {
                            let switched_account = row.external_subject != subject;
                            let mut am: user_watchlist_links::ActiveModel = row.into();
                            am.external_subject = Set(subject);
                            if username.is_some() {
                                am.external_username = Set(username);
                            }
                            am.api_key_enc = Set(enc);
                            am.token_stale = Set(false);
                            if let Some(ar) = auto_request_enabled {
                                am.auto_request_enabled = Set(ar);
                            }
                            am.token_updated_at = Set(Some(now));
                            am.updated_at = Set(now);
                            if switched_account {
                                am.last_synced_at = Set(None);
                                user_watchlist_items::Entity::delete_many()
                                    .filter(user_watchlist_items::Column::UserId.eq(&uid_str))
                                    .filter(
                                        user_watchlist_items::Column::Source
                                            .eq(WatchlistSource::MdbList.as_str()),
                                    )
                                    .exec(tx)
                                    .await?;
                            }
                            am.update(tx).await.map(|_| ())
                        }
                        None => {
                            let am = user_watchlist_links::ActiveModel {
                                user_id: Set(uid_str),
                                provider: Set(PROVIDER_MDBLIST.to_string()),
                                external_subject: Set(subject),
                                external_username: Set(username),
                                api_key_enc: Set(enc),
                                auto_request_enabled: Set(auto_request_enabled.unwrap_or(false)),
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
                                "This MDBList account is already linked to another user"
                                    .to_string(),
                            )
                        } else {
                            CoreError::from(e)
                        }
                    })
                })
            })
            .await?;

        self.get_mdblist_link_status(user_id).await
    }

    pub async fn update_mdblist_auto_request(
        &self,
        user_id: UserId,
        auto_request_enabled: bool,
    ) -> Result<MdbListAccountLinkStatus, CoreError> {
        let now = Utc::now().fixed_offset();
        let found = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let Some(row) = user_watchlist_links::Entity::find()
                        .filter(user_watchlist_links::Column::UserId.eq(user_id.to_string()))
                        .filter(user_watchlist_links::Column::Provider.eq(PROVIDER_MDBLIST))
                        .one(tx)
                        .await?
                    else {
                        return Ok::<bool, CoreError>(false);
                    };
                    let mut am: user_watchlist_links::ActiveModel = row.into();
                    am.auto_request_enabled = Set(auto_request_enabled);
                    am.updated_at = Set(now);
                    am.update(tx).await?;
                    Ok(true)
                })
            })
            .await?;
        if !found {
            return Err(CoreError::NotFound(format!(
                "MDBList account link not found for user {user_id}"
            )));
        }
        self.get_mdblist_link_status(user_id).await
    }

    pub async fn unlink_mdblist_account(&self, user_id: UserId) -> Result<(), CoreError> {
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    user_watchlist_links::Entity::delete_many()
                        .filter(user_watchlist_links::Column::UserId.eq(user_id.to_string()))
                        .filter(user_watchlist_links::Column::Provider.eq(PROVIDER_MDBLIST))
                        .exec(tx)
                        .await?;
                    user_watchlist_items::Entity::delete_many()
                        .filter(user_watchlist_items::Column::UserId.eq(user_id.to_string()))
                        .filter(
                            user_watchlist_items::Column::Source
                                .eq(WatchlistSource::MdbList.as_str()),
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

    pub async fn sync_all_mdblist_watchlists(
        &self,
        cancel: CancellationToken,
    ) -> Result<MdbListWatchlistSyncBatchResult, CoreError> {
        let conn = self.db.read().conn();
        let rows = user_watchlist_links::Entity::find()
            .filter(user_watchlist_links::Column::Provider.eq(PROVIDER_MDBLIST))
            .all(conn)
            .await?;
        if rows.is_empty() {
            return Ok(MdbListWatchlistSyncBatchResult::default());
        }

        let user_ids: Vec<String> = rows.iter().map(|r| r.user_id.clone()).collect();
        let active_user_ids = IamService::filter_active_user_ids_conn(conn, &user_ids).await?;

        let mut batch = MdbListWatchlistSyncBatchResult::default();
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
            match self.sync_mdblist_watchlist_for_user(uid, cancel.clone()).await {
                Ok(res) => {
                    batch.total_upserted += res.upserted;
                    batch.total_requests_created += res.requests_created;
                    batch.results.push(res);
                }
                Err(err) => {
                    tracing::warn!(user_id = %uid, error = %err, "MDBList watchlist sync failed for user");
                    batch.users_failed += 1;
                }
            }
        }
        Ok(batch)
    }

    /// Syncs a user's linked MDBList watchlist into `user_watchlist_items` and optionally
    /// creates auto-requests for unowned items via the unified auto-request engine.
    /// Marks `token_stale` on 401 and skips pruning when truncated or cancelled.
    pub async fn sync_mdblist_watchlist_for_user(
        &self,
        user_id: UserId,
        cancel: CancellationToken,
    ) -> Result<MdbListWatchlistSyncUserResult, CoreError> {
        let conn = self.db.read().conn();
        if IamService::load_active_principal_conn(conn, user_id)
            .await?
            .is_none()
        {
            return Ok(MdbListWatchlistSyncUserResult {
                user_id: user_id.to_string(),
                ..Default::default()
            });
        }

        let link = user_watchlist_links::Entity::find()
            .filter(user_watchlist_links::Column::UserId.eq(user_id.to_string()))
            .filter(user_watchlist_links::Column::Provider.eq(PROVIDER_MDBLIST))
            .one(conn)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("MDBList account link not found for user {user_id}"))
            })?;

        let enc = link.api_key_enc.trim();
        if enc.is_empty() {
            return Err(CoreError::validation(
                "MDBList API key is not linked for this user",
                None::<&str>,
            ));
        }
        let api_key = self.decrypt_mdblist_api_key(user_id, enc)?;
        let expected_enc = enc.to_string();
        let link_id = link.id;
        let auto_request_enabled = link.auto_request_enabled;

        let client = self
            .settings
            .mdblist_client_with_key(Some(api_key.expose_secret()))
            .await?;

        let mut all_items = Vec::new();
        let mut offset = 0u32;
        let mut exhausted = false;
        let mut hit_item_cap = false;

        for _ in 0..MDBLIST_WATCHLIST_MAX_PAGES {
            if cancel.is_cancelled() {
                break;
            }
            match client
                .get_watchlist_items(MDBLIST_WATCHLIST_PAGE_SIZE, offset)
                .await
            {
                Ok(page) => {
                    if page.raw_count == 0 {
                        exhausted = true;
                        break;
                    }
                    let remaining_cap = MDBLIST_WATCHLIST_MAX_ITEMS.saturating_sub(all_items.len());
                    if page.items.len() > remaining_cap {
                        all_items.extend(page.items.into_iter().take(remaining_cap));
                        hit_item_cap = true;
                        break;
                    }
                    all_items.extend(page.items);
                    offset = offset.saturating_add(page.raw_count as u32);
                    if (page.raw_count as u32) < MDBLIST_WATCHLIST_PAGE_SIZE {
                        exhausted = true;
                        break;
                    }
                }
                Err(err) => {
                    if err
                        .downcast_ref::<MdbListApiError>()
                        .is_some_and(MdbListApiError::is_unauthorized)
                    {
                        self.mark_mdblist_token_stale_if_unchanged(link_id, &expected_enc, true)
                            .await;
                        return Ok(MdbListWatchlistSyncUserResult {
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

        let truncated = hit_item_cap || !exhausted || cancel.is_cancelled();
        if truncated {
            tracing::warn!(
                user_id = %user_id,
                fetched = all_items.len(),
                cancelled = cancel.is_cancelled(),
                "Skipping MDBList watchlist pruning because sync was truncated or cancelled"
            );
        }

        let now = Utc::now().fixed_offset();
        let mut resolved = Vec::new();
        let mut current_keys: HashSet<(String, i32)> = HashSet::new();
        for item in &all_items {
            let Some(tmdb_id) = item.tmdb_id.filter(|&id| id > 0) else {
                continue;
            };
            let mt_str = item.media_type.as_str().to_string();
            if current_keys.insert((mt_str.clone(), tmdb_id)) {
                let poster_url = crate::sanitize_poster_url(item.poster_url.as_deref());
                resolved.push((mt_str, item.media_type, tmdb_id, item, poster_url));
            }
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
                source: Set(WatchlistSource::MdbList.as_str().to_string()),
                external_rating_key: Set(None),
                added_at: Set(now),
                synced_at: Set(Some(now)),
                ..Default::default()
            })
            .collect();

        let expected_enc_tx = expected_enc.clone();
        let commit_res = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let lock_key = format!("marquee:watchlist:sync:{user_id}:mdblist");
                    acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;

                    if IamService::load_active_principal_conn(tx, user_id)
                        .await?
                        .is_none()
                    {
                        return Ok::<Option<usize>, CoreError>(None);
                    }
                    let Some(link_row) = user_watchlist_links::Entity::find_by_id(link_id)
                        .one(tx)
                        .await?
                    else {
                        return Ok::<Option<usize>, CoreError>(None);
                    };
                    if link_row.api_key_enc.trim() != expected_enc_tx {
                        return Ok::<Option<usize>, CoreError>(None);
                    }

                    let mut rm_count = 0usize;
                    if !truncated {
                        let existing = user_watchlist_items::Entity::find()
                            .filter(user_watchlist_items::Column::UserId.eq(user_id.to_string()))
                            .filter(
                                user_watchlist_items::Column::Source
                                    .eq(WatchlistSource::MdbList.as_str()),
                            )
                            .all(tx)
                            .await?;
                        let stale_ids: Vec<i64> = existing
                            .into_iter()
                            .filter(|row| {
                                !current_keys_clone.contains(&(row.media_type.clone(), row.tmdb_id))
                            })
                            .map(|row| row.id)
                            .collect();
                        for chunk in stale_ids.chunks(500) {
                            rm_count = rm_count.saturating_add(
                                user_watchlist_items::Entity::delete_many()
                                    .filter(user_watchlist_items::Column::Id.is_in(chunk.to_vec()))
                                    .exec(tx)
                                    .await?
                                    .rows_affected as usize,
                            );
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
                                    user_watchlist_items::Column::SyncedAt,
                                ])
                                .to_owned(),
                            )
                            .exec(tx)
                            .await?;
                    }

                    let mut link_am: user_watchlist_links::ActiveModel = link_row.into();
                    link_am.token_stale = Set(false);
                    link_am.last_synced_at = Set(Some(now));
                    link_am.updated_at = Set(now);
                    link_am.update(tx).await?;

                    Ok::<Option<usize>, CoreError>(Some(rm_count))
                })
            })
            .await?;

        let Some(removed) = commit_res else {
            return Ok(MdbListWatchlistSyncUserResult {
                user_id: user_id.to_string(),
                fetched: all_items.len(),
                ..Default::default()
            });
        };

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
                RequestSource::MdbListWatchlist,
                Some("Auto-requested from MDBList Watchlist"),
                &cancel,
            )
            .await;

        self.events.publish(DomainEvent::WatchlistUpdated { user_id });
        Ok(MdbListWatchlistSyncUserResult {
            user_id: user_id.to_string(),
            fetched: all_items.len(),
            upserted,
            removed,
            requests_created,
            token_stale: false,
            truncated,
        })
    }

    async fn mark_mdblist_token_stale_if_unchanged(
        &self,
        link_id: i64,
        expected_enc: &str,
        stale: bool,
    ) {
        let now = Utc::now().fixed_offset();
        let expected_enc = expected_enc.to_string();
        let _ = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    if let Some(row) = user_watchlist_links::Entity::find_by_id(link_id)
                        .one(tx)
                        .await?
                        && row.api_key_enc.trim() == expected_enc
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
}

pub struct MdbListWatchlistSyncJobHandler;

#[async_trait]
impl JobHandler for MdbListWatchlistSyncJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        if let Some(uid_str) = ctx.payload.get("user_id").and_then(Value::as_str) {
            let uid = UserId::from_str(uid_str).map_err(|e| {
                anyhow::anyhow!("Invalid user_id in mdblist_watchlist_sync payload: {e}")
            })?;
            let res = ctx
                .runtime
                .watchlist
                .sync_mdblist_watchlist_for_user(uid, ctx.cancel.clone())
                .await?;
            return Ok(Some(serde_json::to_value(res)?));
        }

        let batch = ctx
            .runtime
            .watchlist
            .sync_all_mdblist_watchlists(ctx.cancel.clone())
            .await?;
        Ok(Some(json!({
            "users_processed": batch.users_processed,
            "users_failed": batch.users_failed,
            "total_upserted": batch.total_upserted,
            "total_requests_created": batch.total_requests_created,
        })))
    }
}
