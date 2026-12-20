//! Per-user MDBList account linking and watchlist sync + auto-request job handler.
//!
//! Owns encrypted MDBList API key storage on `user_identities`, paginated watchlist sync into
//! `user_watchlist_items`, and batched auto-request creation. Does *not* own Plex watchlist sync
//! (`watchlist::plex_sync`) or local bookmark CRUD (`watchlist::mod`).
//! Invariants: MDBList HTTP calls run outside DB write transactions; auto-request pre-checks
//! batch `media_external_ids` and `media_requests` lookups to avoid N+1 queries.

use std::collections::HashSet;
use std::str::FromStr;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use marquee_db::entities::{
    media_external_ids, media_requests, user_identities, user_watchlist_items, users,
};
use marquee_domain::{
    ExternalIdProvider, MediaType, RequestSource, UserId, WatchlistSource,
};
use marquee_integrations::MdbListApiError;
use marquee_integrations::http::redact_urls_in_text;
use sea_orm::sea_query::OnConflict;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QuerySelect, Set};
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use super::WatchlistService;
use crate::auth::load_principal_conn;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::jobs::{JobContext, JobHandler};
use crate::requests::CreateRequestInput;

pub const JOB_MDBLIST_WATCHLIST_SYNC: &str = "mdblist_watchlist_sync";
const PROVIDER_MDBLIST: &str = "mdblist";

fn mdblist_identity_token_aad(user_id: UserId) -> String {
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
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct MdbListWatchlistSyncBatchResult {
    pub users_processed: usize,
    pub users_failed: usize,
    pub total_upserted: usize,
    pub total_requests_created: usize,
    pub results: Vec<MdbListWatchlistSyncUserResult>,
}

fn parse_meta_map(raw: Option<&str>) -> Map<String, Value> {
    raw.and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn tmdb_provider_for(mt: MediaType) -> ExternalIdProvider {
    match mt {
        MediaType::Movie => ExternalIdProvider::TmdbMovie,
        MediaType::Series | MediaType::Anime => ExternalIdProvider::TmdbTv,
    }
}

impl WatchlistService {
    pub async fn get_mdblist_link_status(
        &self,
        user_id: UserId,
    ) -> Result<MdbListAccountLinkStatus, CoreError> {
        let conn = self.db.read().conn();
        let ident = user_identities::Entity::find()
            .filter(user_identities::Column::UserId.eq(user_id.to_string()))
            .filter(user_identities::Column::Provider.eq(PROVIDER_MDBLIST))
            .one(conn)
            .await?;
        let Some(row) = ident else {
            return Ok(MdbListAccountLinkStatus {
                linked: false,
                username: None,
                token_stale: false,
                auto_request_enabled: false,
                last_synced_at: None,
            });
        };
        let meta = parse_meta_map(row.metadata_json.as_deref());
        let username = meta
            .get("username")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let token_stale = meta
            .get("token_stale")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let auto_request_enabled = meta
            .get("auto_request_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let last_synced_at = meta
            .get("last_synced_at")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&Utc));
        Ok(MdbListAccountLinkStatus {
            linked: row.access_token_enc.is_some(),
            username,
            token_stale,
            auto_request_enabled,
            last_synced_at,
        })
    }

    pub async fn link_mdblist_account(
        &self,
        user_id: UserId,
        api_key: &str,
        auto_request_enabled: Option<bool>,
    ) -> Result<MdbListAccountLinkStatus, CoreError> {
        let clean_key = api_key.trim();
        if clean_key.is_empty() {
            return Err(CoreError::validation(
                "MDBList API key cannot be empty",
                Some("api_key"),
            ));
        }

        // Validate key against MDBList /user outside any DB write tx.
        let client = self
            .settings
            .mdblist_client_with_key(Some(clean_key))
            .await?;
        let info = client
            .get_user_info()
            .await
            .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;

        let subject = info
            .user_id
            .map(|id| id.to_string())
            .or_else(|| info.username.clone())
            .unwrap_or_else(|| user_id.to_string());
        let aad = mdblist_identity_token_aad(user_id);
        let enc = self
            .secret_key
            .encrypt_with_aad(clean_key, aad.as_bytes())
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Encrypt MDBList key failed: {e}")))?;
        let now = Utc::now().fixed_offset();
        let username = info.username.clone();

        self.db
            .write_tx(|tx| {
                let subject = subject.clone();
                let enc = enc.clone();
                let username = username.clone();
                Box::pin(async move {
                    let existing = user_identities::Entity::find()
                        .filter(user_identities::Column::UserId.eq(user_id.to_string()))
                        .filter(user_identities::Column::Provider.eq(PROVIDER_MDBLIST))
                        .one(tx)
                        .await?;
                    match existing {
                        Some(row) => {
                            let mut meta = parse_meta_map(row.metadata_json.as_deref());
                            if let Some(u) = username {
                                meta.insert("username".to_string(), Value::String(u));
                            }
                            meta.remove("token_stale");
                            if let Some(ar) = auto_request_enabled {
                                meta.insert("auto_request_enabled".to_string(), Value::Bool(ar));
                            }
                            let mut am: user_identities::ActiveModel = row.into();
                            am.provider_subject = Set(subject);
                            am.metadata_json = Set(serde_json::to_string(&Value::Object(meta)).ok());
                            am.access_token_enc = Set(Some(enc));
                            am.token_updated_at = Set(Some(now));
                            am.updated_at = Set(now);
                            am.update(tx).await?;
                        }
                        None => {
                            let mut meta = Map::new();
                            if let Some(u) = username {
                                meta.insert("username".to_string(), Value::String(u));
                            }
                            meta.insert(
                                "auto_request_enabled".to_string(),
                                Value::Bool(auto_request_enabled.unwrap_or(false)),
                            );
                            let am = user_identities::ActiveModel {
                                user_id: Set(user_id.to_string()),
                                provider: Set(PROVIDER_MDBLIST.to_string()),
                                provider_subject: Set(subject),
                                metadata_json: Set(serde_json::to_string(&Value::Object(meta)).ok()),
                                access_token_enc: Set(Some(enc)),
                                token_updated_at: Set(Some(now)),
                                created_at: Set(now),
                                updated_at: Set(now),
                                ..Default::default()
                            };
                            am.insert(tx).await?;
                        }
                    }
                    Ok::<(), CoreError>(())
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
                    let Some(row) = user_identities::Entity::find()
                        .filter(user_identities::Column::UserId.eq(user_id.to_string()))
                        .filter(user_identities::Column::Provider.eq(PROVIDER_MDBLIST))
                        .one(tx)
                        .await?
                    else {
                        return Ok::<bool, CoreError>(false);
                    };
                    let mut meta = parse_meta_map(row.metadata_json.as_deref());
                    meta.insert(
                        "auto_request_enabled".to_string(),
                        Value::Bool(auto_request_enabled),
                    );
                    let mut am: user_identities::ActiveModel = row.into();
                    am.metadata_json = Set(serde_json::to_string(&Value::Object(meta)).ok());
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
                    user_identities::Entity::delete_many()
                        .filter(user_identities::Column::UserId.eq(user_id.to_string()))
                        .filter(user_identities::Column::Provider.eq(PROVIDER_MDBLIST))
                        .exec(tx)
                        .await?;
                    user_watchlist_items::Entity::delete_many()
                        .filter(user_watchlist_items::Column::UserId.eq(user_id.to_string()))
                        .filter(user_watchlist_items::Column::Source.eq(WatchlistSource::MdbList.as_str()))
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
        let rows = user_identities::Entity::find()
            .filter(user_identities::Column::Provider.eq(PROVIDER_MDBLIST))
            .filter(user_identities::Column::AccessTokenEnc.is_not_null())
            .all(self.db.read().conn())
            .await?;

        let mut batch = MdbListWatchlistSyncBatchResult::default();
        for row in rows {
            if cancel.is_cancelled() {
                break;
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
    /// creates auto-requests for unowned items (skipping items already in catalog or previously
    /// requested). Marks `token_stale` on 401 and publishes `DomainEvent::WatchlistUpdated`.
    pub async fn sync_mdblist_watchlist_for_user(
        &self,
        user_id: UserId,
        cancel: CancellationToken,
    ) -> Result<MdbListWatchlistSyncUserResult, CoreError> {
        let ident = user_identities::Entity::find()
            .filter(user_identities::Column::UserId.eq(user_id.to_string()))
            .filter(user_identities::Column::Provider.eq(PROVIDER_MDBLIST))
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("MDBList account link not found for user {user_id}"))
            })?;

        let enc = ident
            .access_token_enc
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                CoreError::validation(
                    "MDBList API key is not linked for this user",
                    None::<&str>,
                )
            })?;
        let aad = mdblist_identity_token_aad(user_id);
        let api_key = self
            .secret_key
            .decrypt_with_aad(enc, aad.as_bytes())
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Decrypt MDBList key failed: {e}")))?;

        let meta = parse_meta_map(ident.metadata_json.as_deref());
        let auto_request_enabled = meta
            .get("auto_request_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let client = self
            .settings
            .mdblist_client_with_key(Some(api_key.expose_secret()))
            .await?;

        let mut all_items = Vec::new();
        let mut offset = 0u32;
        loop {
            if cancel.is_cancelled() {
                break;
            }
            match client.get_watchlist_items(200, offset).await {
                Ok(page) => {
                    let n = page.len();
                    all_items.extend(page);
                    if n < 200 || all_items.len() >= 1000 {
                        break;
                    }
                    offset = offset.saturating_add(n as u32);
                }
                Err(err) => {
                    if err
                        .downcast_ref::<MdbListApiError>()
                        .is_some_and(MdbListApiError::is_unauthorized)
                    {
                        self.mark_mdblist_token_stale(ident.id, true).await;
                        return Ok(MdbListWatchlistSyncUserResult {
                            user_id: user_id.to_string(),
                            token_stale: true,
                            ..Default::default()
                        });
                    }
                    return Err(CoreError::External(redact_urls_in_text(&err.to_string())));
                }
            }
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
                resolved.push((mt_str, item.media_type, tmdb_id, item));
            }
        }

        let upserted = resolved.len();
        let current_keys_clone = current_keys.clone();
        let models: Vec<user_watchlist_items::ActiveModel> = resolved
            .iter()
            .map(|(mt_str, _, tmdb_id, item)| user_watchlist_items::ActiveModel {
                user_id: Set(user_id.to_string()),
                media_type: Set(mt_str.clone()),
                tmdb_id: Set(*tmdb_id),
                tvdb_id: Set(item.tvdb_id),
                imdb_id: Set(item.imdb_id.clone()),
                title: Set(item.title.chars().take(500).collect()),
                year: Set(item.year),
                poster_url: Set(item.poster_url.clone()),
                source: Set(WatchlistSource::MdbList.as_str().to_string()),
                external_rating_key: Set(None),
                added_at: Set(now),
                synced_at: Set(Some(now)),
                ..Default::default()
            })
            .collect();

        let removed = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let existing = user_watchlist_items::Entity::find()
                        .filter(user_watchlist_items::Column::UserId.eq(user_id.to_string()))
                        .filter(
                            user_watchlist_items::Column::Source
                                .eq(WatchlistSource::MdbList.as_str()),
                        )
                        .all(tx)
                        .await?;
                    let mut rm_count = 0usize;
                    for row in existing {
                        if !current_keys_clone.contains(&(row.media_type.clone(), row.tmdb_id)) {
                            user_watchlist_items::Entity::delete_by_id(row.id)
                                .exec(tx)
                                .await?;
                            rm_count += 1;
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
                    Ok::<usize, CoreError>(rm_count)
                })
            })
            .await?;

        self.mark_mdblist_synced(ident.id).await;

        let mut requests_created = 0usize;
        if auto_request_enabled && !resolved.is_empty() {
            let conn = self.db.read().conn();
            if let Ok(Some(user_model)) = users::Entity::find_by_id(user_id.to_string())
                .one(conn)
                .await
                && !user_model.disabled
                && let Ok(principal) = load_principal_conn(conn, &user_model).await
                && (principal.has_permission("requests.create")
                    || principal.has_permission("requests.manage"))
            {
                let movie_profile_id = self
                    .default_granted_profile_id(&principal, MediaType::Movie)
                    .await;
                let tv_profile_id = self
                    .default_granted_profile_id(&principal, MediaType::Series)
                    .await;
                if movie_profile_id.is_some() || tv_profile_id.is_some() {
                    let uid_str = user_id.to_string();
                    let tmdb_strings: Vec<String> = resolved
                        .iter()
                        .map(|(_, _, tmdb_id, _)| tmdb_id.to_string())
                        .collect();
                    let tmdb_ints: Vec<i32> =
                        resolved.iter().map(|(_, _, tmdb_id, _)| *tmdb_id).collect();

                    let mut catalog_keys: HashSet<(String, String)> = HashSet::new();
                    for chunk in tmdb_strings.chunks(500) {
                        let rows: Vec<(String, String)> = media_external_ids::Entity::find()
                            .select_only()
                            .column(media_external_ids::Column::Provider)
                            .column(media_external_ids::Column::ExternalId)
                            .filter(media_external_ids::Column::Provider.is_in([
                                ExternalIdProvider::TmdbMovie.as_str(),
                                ExternalIdProvider::TmdbTv.as_str(),
                            ]))
                            .filter(media_external_ids::Column::ExternalId.is_in(chunk.to_vec()))
                            .into_tuple()
                            .all(conn)
                            .await
                            .unwrap_or_default();
                        catalog_keys.extend(rows);
                    }

                    let mut prior_user_reqs: HashSet<(MediaType, i32)> = HashSet::new();
                    for chunk in tmdb_ints.chunks(500) {
                        let rows: Vec<(String, i32)> = media_requests::Entity::find()
                            .select_only()
                            .column(media_requests::Column::MediaType)
                            .column(media_requests::Column::TmdbId)
                            .filter(media_requests::Column::UserId.eq(&uid_str))
                            .filter(media_requests::Column::TmdbId.is_in(chunk.to_vec()))
                            .into_tuple()
                            .all(conn)
                            .await
                            .unwrap_or_default();
                        for (mt_raw, tid) in rows {
                            if let Ok(mt) = MediaType::from_str(&mt_raw) {
                                prior_user_reqs.insert((mt, tid));
                            }
                        }
                    }

                    let mut movie_quota_exhausted = false;
                    let mut tv_quota_exhausted = false;

                    for (_, mt, tmdb_id, item) in &resolved {
                        if cancel.is_cancelled() {
                            break;
                        }
                        let (profile_id, quota_exhausted) = match mt {
                            MediaType::Movie => (movie_profile_id, &mut movie_quota_exhausted),
                            MediaType::Series | MediaType::Anime => {
                                (tv_profile_id, &mut tv_quota_exhausted)
                            }
                        };
                        let Some(profile_id) = profile_id else {
                            continue;
                        };
                        if *quota_exhausted {
                            continue;
                        }
                        if catalog_keys
                            .contains(&(tmdb_provider_for(*mt).as_str().to_string(), tmdb_id.to_string()))
                        {
                            continue;
                        }
                        if prior_user_reqs.contains(&(*mt, *tmdb_id)) {
                            continue;
                        }
                        let is_tv = matches!(mt, MediaType::Series | MediaType::Anime);
                        let req_input = CreateRequestInput {
                            media_type: *mt,
                            tmdb_id: *tmdb_id,
                            tvdb_id: item.tvdb_id,
                            imdb_id: item.imdb_id.clone(),
                            title: Some(item.title.clone()),
                            year: item.year,
                            poster_url: item.poster_url.clone(),
                            quality_profile_id: profile_id,
                            target_library_id: None,
                            seasons: Vec::new(),
                            all_seasons: is_tv,
                            monitor_future_seasons: is_tv,
                            note: Some("Auto-requested from MDBList Watchlist".to_string()),
                            source: RequestSource::MdbListWatchlist,
                        };
                        match self.requests.create_request(&principal, req_input).await {
                            Ok(_) => {
                                requests_created += 1;
                                prior_user_reqs.insert((*mt, *tmdb_id));
                            }
                            Err(CoreError::TooManyRequests(_)) => {
                                *quota_exhausted = true;
                            }
                            Err(_) => {}
                        }
                    }
                }
            }
        }

        self.events.publish(DomainEvent::WatchlistUpdated { user_id });
        Ok(MdbListWatchlistSyncUserResult {
            user_id: user_id.to_string(),
            fetched: all_items.len(),
            upserted,
            removed,
            requests_created,
            token_stale: false,
        })
    }

    async fn mark_mdblist_token_stale(&self, identity_id: i64, stale: bool) {
        let now = Utc::now().fixed_offset();
        let _ = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    if let Some(row) = user_identities::Entity::find_by_id(identity_id)
                        .one(tx)
                        .await?
                    {
                        let mut meta = parse_meta_map(row.metadata_json.as_deref());
                        if stale {
                            meta.insert("token_stale".to_string(), Value::Bool(true));
                        } else {
                            meta.remove("token_stale");
                        }
                        let mut am: user_identities::ActiveModel = row.into();
                        am.metadata_json = Set(serde_json::to_string(&Value::Object(meta)).ok());
                        am.updated_at = Set(now);
                        am.update(tx).await?;
                    }
                    Ok::<(), CoreError>(())
                })
            })
            .await;
    }

    async fn mark_mdblist_synced(&self, identity_id: i64) {
        let now = Utc::now();
        let now_fixed = now.fixed_offset();
        let _ = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    if let Some(row) = user_identities::Entity::find_by_id(identity_id)
                        .one(tx)
                        .await?
                    {
                        let mut meta = parse_meta_map(row.metadata_json.as_deref());
                        meta.remove("token_stale");
                        meta.insert("last_synced_at".to_string(), Value::String(now.to_rfc3339()));
                        let mut am: user_identities::ActiveModel = row.into();
                        am.metadata_json = Set(serde_json::to_string(&Value::Object(meta)).ok());
                        am.updated_at = Set(now_fixed);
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
