//! Media server integration orchestration, encrypted token storage, and outbox refresh fan-out.
//!
//! Owns CRUD over `media_servers`, per-row AEAD encryption of API tokens, Plex PIN discovery
//! coordination, connection tests, and bounded-concurrency refresh dispatch (via `outbox_events`).
//! Does *not* own provider-specific HTTP protocol details (`marquee-integrations::media_servers`)
//! or external user federation (`external_auth/`).
//! Invariants: all outbound media server HTTP calls run outside DB write transactions; all targets
//! are constructed via `build_media_server_client(...)` using the instance's persistent
//! `auth.plex_client_id` from `ConfigStore`; `machine_id` is persisted on create/update/test.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures::stream::{self, StreamExt};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use marquee_db::{
    DbPools,
    entities::{media_server_tags, media_servers, tags, version_target_tags, version_targets},
};
use marquee_domain::{MediaServerId, MediaServerType, TagId};
use marquee_integrations::http::{
    HttpClientFactory, is_ssrf_blocked_error, redact_urls_in_text, same_url_origin,
    validate_base_url,
};
use marquee_integrations::media_servers::{
    MediaServerClient, MediaServerConfig, MediaServerContext, MediaServerEvent,
    MediaServerSectionCache, MediaServerTestResult, PathMapping, PlexDiscoveryStore,
    build_media_server_client, media_server_capabilities,
    plex_discovery::{
        PlexDiscoveryPinError, PlexDiscoveryPollResponse, PlexPinResponse, create_discovery_pin,
        poll_discovery_pin,
    },
};
use marquee_integrations::resilience::ClassifiedHttpError;

use crate::config_store::ConfigStore;
use crate::error::{CoreError, is_unique_violation};
use crate::media_fs::OUTBOX_TOPIC_MEDIA_SERVER_REFRESH;
use crate::outbox::{OutboxDispatchError, OutboxHandler};

const MEDIA_SERVER_FANOUT_CONCURRENCY: usize = 4;

const MEDIA_SERVER_TOKEN_AAD: &[u8] = b"marquee:media_server:api_token";
const DEFAULT_PLEX_API_BASE: &str = "https://plex.tv";
const MAX_PATH_MAPPINGS: usize = 64;

pub(crate) fn media_server_row_aad(id: i64) -> Vec<u8> {
    format!("media_servers:{id}:api_token").into_bytes()
}

/// Decrypt a persisted `media_servers.api_token_enc` ciphertext using per-row AAD, falling back
/// to the legacy static AAD for rows encrypted prior to per-row AAD hardening.
fn decrypt_media_server_token(
    secret_key: &crate::crypto::SecretKey,
    id: i64,
    enc: Option<&str>,
) -> Result<SecretString, CoreError> {
    let Some(cipher) = enc.filter(|s| !s.is_empty()) else {
        return Err(CoreError::validation(
            "Media server has no API token configured",
            Some("api_token"),
        ));
    };
    let aad = media_server_row_aad(id);
    if let Ok(dec) = secret_key.decrypt_with_aad(cipher, &aad) {
        return Ok(dec);
    }
    Ok(secret_key.decrypt_with_aad(cipher, MEDIA_SERVER_TOKEN_AAD)?)
}

/// Decrypted read-only connection details for an existing media server row, exposed to
/// Core federation services (e.g. Jellyfin user directory discovery) so they never query
/// `media_servers` or decrypt its API tokens directly.
#[derive(Clone)]
pub(crate) struct MediaServerConnectionInfo {
    pub id: MediaServerId,
    pub name: String,
    pub server_type: MediaServerType,
    pub base_url: String,
    pub allow_insecure_tls: bool,
    pub api_token: SecretString,
}

impl std::fmt::Debug for MediaServerConnectionInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaServerConnectionInfo")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("server_type", &self.server_type)
            .field("base_url", &self.base_url)
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .field("api_token", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaServerView {
    pub id: MediaServerId,
    pub name: String,
    pub server_type: MediaServerType,
    pub base_url: String,
    pub has_api_token: bool,
    pub allow_insecure_tls: bool,
    pub enabled: bool,
    pub notify_on_import: bool,
    pub notify_on_upgrade: bool,
    pub notify_on_rename: bool,
    pub notify_on_delete: bool,
    #[serde(default)]
    pub tag_ids: Vec<TagId>,
    pub path_mappings: Vec<PathMapping>,
    pub server_name: Option<String>,
    pub server_version: Option<String>,
    pub machine_id: Option<String>,
    pub last_status: Option<String>,
    pub last_error: Option<String>,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Deserialize)]
pub struct SaveMediaServerInput {
    pub name: String,
    pub server_type: MediaServerType,
    pub base_url: String,
    /// Plaintext token; `None` preserves existing token on update, `Some("")` clears it.
    pub api_token: Option<String>,
    /// Optional Plex PIN discovery session token (resolved server-side via `PlexDiscoveryStore`).
    pub plex_discovery_token: Option<String>,
    pub plex_machine_id: Option<String>,
    #[serde(default)]
    pub allow_insecure_tls: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub notify_on_import: bool,
    #[serde(default = "default_true")]
    pub notify_on_upgrade: bool,
    #[serde(default = "default_true")]
    pub notify_on_rename: bool,
    #[serde(default = "default_true")]
    pub notify_on_delete: bool,
    #[serde(default)]
    pub tag_ids: Vec<TagId>,
    #[serde(default)]
    pub path_mappings: Vec<PathMapping>,
}

impl std::fmt::Debug for SaveMediaServerInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaveMediaServerInput")
            .field("name", &self.name)
            .field("server_type", &self.server_type)
            .field("base_url", &self.base_url)
            .field("api_token", &self.api_token.as_ref().map(|_| "[REDACTED]"))
            .field(
                "plex_discovery_token",
                &self.plex_discovery_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("plex_machine_id", &self.plex_machine_id)
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .field("enabled", &self.enabled)
            .field("notify_on_import", &self.notify_on_import)
            .field("notify_on_upgrade", &self.notify_on_upgrade)
            .field("notify_on_rename", &self.notify_on_rename)
            .field("notify_on_delete", &self.notify_on_delete)
            .field("path_mappings", &self.path_mappings)
            .finish()
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaServerRefreshOutcome {
    pub server_id: MediaServerId,
    pub server_name: String,
    pub ok: bool,
    pub message: String,
}

#[derive(Debug, Clone)]
struct DetailedRefreshOutcome {
    outcome: MediaServerRefreshOutcome,
    persist_status: bool,
    permanent: bool,
    retry_after: Option<StdDuration>,
}

fn classify_delivery_error(err: &anyhow::Error) -> (bool, Option<StdDuration>) {
    if let Some(http_err) = err.downcast_ref::<ClassifiedHttpError>() {
        return (http_err.permanent, http_err.retry_after);
    }
    if is_ssrf_blocked_error(err.as_ref()) {
        return (true, None);
    }
    (false, None)
}

#[derive(Clone)]
pub struct MediaServerService {
    db: DbPools,
    secret_key: Arc<crate::crypto::SecretKey>,
    http: HttpClientFactory,
    config_store: Option<ConfigStore>,
    plex_discovery: PlexDiscoveryStore,
    section_cache: MediaServerSectionCache,
    plex_api_base: String,
}

impl MediaServerService {
    pub fn new(
        db: DbPools,
        secret_key: Arc<crate::crypto::SecretKey>,
        http: HttpClientFactory,
    ) -> Self {
        Self {
            db,
            secret_key,
            http,
            config_store: None,
            plex_discovery: PlexDiscoveryStore::new(),
            section_cache: MediaServerSectionCache::new(),
            plex_api_base: DEFAULT_PLEX_API_BASE.to_string(),
        }
    }

    pub fn with_config_store(mut self, config_store: ConfigStore) -> Self {
        self.config_store = Some(config_store);
        self
    }

    pub fn with_plex_api_base(mut self, base: impl Into<String>) -> Self {
        self.plex_api_base = base.into().trim_end_matches('/').to_string();
        self
    }

    pub fn plex_discovery(&self) -> &PlexDiscoveryStore {
        &self.plex_discovery
    }

    async fn instance_client_id(&self) -> Result<String, CoreError> {
        crate::config_store::get_or_create_instance_client_id_db(
            &self.db,
            self.config_store.as_ref(),
        )
        .await
    }

    /// Loads decrypted read-only connection metadata for a configured media server.
    pub(crate) async fn get_connection_info(
        &self,
        id: MediaServerId,
    ) -> Result<MediaServerConnectionInfo, CoreError> {
        let row = media_servers::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Media server {id} not found")))?;
        let server_type = MediaServerType::from_str(&row.server_type).map_err(|_| {
            CoreError::validation(
                format!("Unsupported media server type '{}'", row.server_type),
                Some("server_type"),
            )
        })?;
        let api_token =
            decrypt_media_server_token(&self.secret_key, row.id, row.api_token_enc.as_deref())?;
        Ok(MediaServerConnectionInfo {
            id: MediaServerId::new(row.id),
            name: row.name,
            server_type,
            base_url: row.base_url,
            allow_insecure_tls: row.allow_insecure_tls,
            api_token,
        })
    }

    fn model_to_view(row: media_servers::Model, tag_ids: Vec<TagId>) -> MediaServerView {
        let server_type =
            MediaServerType::from_str(&row.server_type).unwrap_or(MediaServerType::Plex);
        let path_mappings: Vec<PathMapping> =
            serde_json::from_str(&row.path_mappings_json).unwrap_or_default();
        MediaServerView {
            id: MediaServerId::new(row.id),
            name: row.name,
            server_type,
            base_url: row.base_url,
            has_api_token: row
                .api_token_enc
                .as_deref()
                .is_some_and(|s| !s.is_empty()),
            allow_insecure_tls: row.allow_insecure_tls,
            enabled: row.enabled,
            notify_on_import: row.notify_on_import,
            notify_on_upgrade: row.notify_on_upgrade,
            notify_on_rename: row.notify_on_rename,
            notify_on_delete: row.notify_on_delete,
            tag_ids,
            path_mappings,
            server_name: row.server_name,
            server_version: row.server_version,
            machine_id: row.machine_id,
            last_status: row.last_status,
            last_error: row.last_error,
            last_synced_at: row.last_synced_at.map(|ts| ts.with_timezone(&Utc)),
            created_at: row.created_at.with_timezone(&Utc),
            updated_at: row.updated_at.with_timezone(&Utc),
        }
    }

    fn validate_input(input: &SaveMediaServerInput) -> Result<(String, String), CoreError> {
        let name = input.name.trim().to_string();
        let name_chars = name.chars().count();
        if name_chars == 0 || name_chars > 128 {
            return Err(CoreError::validation(
                "Media server name must be between 1 and 128 characters",
                Some("name"),
            ));
        }
        if name.chars().any(char::is_control) {
            return Err(CoreError::validation(
                "Media server name must not contain control characters",
                Some("name"),
            ));
        }
        let raw_url = input.base_url.trim();
        if raw_url.chars().any(char::is_control) {
            return Err(CoreError::validation(
                "Media server base_url must not contain control characters",
                Some("base_url"),
            ));
        }
        let base_url = validate_base_url(raw_url, "")
            .map_err(|e| CoreError::validation(e.to_string(), Some("base_url")))?;
        let parsed = url::Url::parse(&base_url)
            .map_err(|_| CoreError::validation("Invalid base_url", Some("base_url")))?;
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(CoreError::validation(
                "Media server base_url must not contain embedded username or password credentials",
                Some("base_url"),
            ));
        }
        validate_path_mappings(&input.path_mappings)?;
        Ok((name, base_url))
    }

    async fn resolve_incoming_token(
        &self,
        actor_user_id: Option<&str>,
        input: &SaveMediaServerInput,
    ) -> Result<Option<String>, CoreError> {
        if let Some(ref raw) = input.api_token {
            return Ok(Some(raw.trim().to_string()));
        }
        if let Some(disc_tok) = input
            .plex_discovery_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !media_server_capabilities(input.server_type).supports_pin_discovery {
                return Err(CoreError::validation(
                    "plex_discovery_token can only be used with media servers that support PIN discovery",
                    Some("plex_discovery_token"),
                ));
            }
            let Some(uid) = actor_user_id else {
                return Err(CoreError::validation(
                    "Authenticated user context is required to resolve plex_discovery_token",
                    Some("plex_discovery_token"),
                ));
            };
            let machine_id = input
                .plex_machine_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    CoreError::validation(
                        "plex_machine_id is required when using plex_discovery_token",
                        Some("plex_machine_id"),
                    )
                })?;
            let (resolved, discovered_uris) = self
                .plex_discovery
                .resolve_token_with_uris(uid, disc_tok, machine_id)
                .await
                .ok_or_else(|| {
                    CoreError::validation(
                        "Plex discovery token is invalid or expired",
                        Some("plex_discovery_token"),
                    )
                })?;
            let target_url = input.base_url.trim();
            if !discovered_uris
                .iter()
                .any(|uri| same_url_origin(uri, target_url))
            {
                return Err(CoreError::validation(
                    "Plex base_url origin must match one of the discovered server connections when using plex_discovery_token",
                    Some("base_url"),
                ));
            }
            return Ok(Some(resolved));
        }
        Ok(None)
    }

    fn row_aad(id: i64) -> Vec<u8> {
        media_server_row_aad(id)
    }

    fn encrypt_token_for_id(&self, id: i64, token: &str) -> Result<Option<String>, CoreError> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let aad = Self::row_aad(id);
        let enc = self.secret_key.encrypt_with_aad(trimmed, &aad)?;
        Ok(Some(enc))
    }

    fn decrypt_token_for_id(
        &self,
        id: i64,
        enc: Option<&str>,
    ) -> Result<SecretString, CoreError> {
        decrypt_media_server_token(&self.secret_key, id, enc)
    }

    fn build_client(
        &self,
        row: &media_servers::Model,
        instance_client_id: String,
    ) -> Result<Box<dyn MediaServerClient>, CoreError> {
        let server_type = MediaServerType::from_str(&row.server_type)
            .map_err(|e| CoreError::Internal(anyhow::anyhow!(e.to_string())))?;
        let api_token = self.decrypt_token_for_id(row.id, row.api_token_enc.as_deref())?;
        let path_mappings: Vec<PathMapping> =
            serde_json::from_str(&row.path_mappings_json).unwrap_or_default();
        let config = MediaServerConfig {
            server_type,
            base_url: row.base_url.clone(),
            api_token,
            allow_insecure_tls: row.allow_insecure_tls,
            path_mappings,
        };
        let ctx = MediaServerContext::new(self.http.clone(), instance_client_id)
            .with_section_cache(self.section_cache.clone());
        Ok(build_media_server_client(config, ctx))
    }

    async fn load_server_tags_map(
        &self,
        server_ids: &[i64],
    ) -> Result<HashMap<i64, Vec<TagId>>, CoreError> {
        if server_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = media_server_tags::Entity::find()
            .filter(media_server_tags::Column::MediaServerId.is_in(server_ids.to_vec()))
            .all(self.db.read().conn())
            .await?;
        let mut map: HashMap<i64, Vec<TagId>> = HashMap::new();
        for r in rows {
            map.entry(r.media_server_id)
                .or_default()
                .push(TagId::new(r.tag_id));
        }
        for ids in map.values_mut() {
            ids.sort_by_key(|t| t.as_i64());
        }
        Ok(map)
    }

    async fn load_refresh_target_tags(
        &self,
        version_target_id: Option<i64>,
        media_item_id: Option<i64>,
    ) -> Result<Option<HashSet<i64>>, CoreError> {
        let conn = self.db.read().conn();
        if let Some(vt_id) = version_target_id {
            let rows = version_target_tags::Entity::find()
                .filter(version_target_tags::Column::VersionTargetId.eq(vt_id))
                .all(conn)
                .await?;
            return Ok(Some(rows.into_iter().map(|r| r.tag_id).collect()));
        }
        if let Some(mid) = media_item_id {
            let vt_ids: Vec<i64> = version_targets::Entity::find()
                .filter(version_targets::Column::MediaItemId.eq(mid))
                .all(conn)
                .await?
                .into_iter()
                .map(|t| t.id)
                .collect();
            if vt_ids.is_empty() {
                return Ok(Some(HashSet::new()));
            }
            let rows = version_target_tags::Entity::find()
                .filter(version_target_tags::Column::VersionTargetId.is_in(vt_ids))
                .all(conn)
                .await?;
            return Ok(Some(rows.into_iter().map(|r| r.tag_id).collect()));
        }
        Ok(None)
    }

    pub async fn list(&self) -> Result<Vec<MediaServerView>, CoreError> {
        let rows = media_servers::Entity::find()
            .order_by_asc(media_servers::Column::Name)
            .all(self.db.read().conn())
            .await?;
        let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
        let mut tags_map = self.load_server_tags_map(&ids).await?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let tag_ids = tags_map.remove(&r.id).unwrap_or_default();
                Self::model_to_view(r, tag_ids)
            })
            .collect())
    }

    pub async fn get(&self, id: MediaServerId) -> Result<MediaServerView, CoreError> {
        let row = media_servers::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Media server {id} not found")))?;
        let mut tags_map = self.load_server_tags_map(&[row.id]).await?;
        let tag_ids = tags_map.remove(&row.id).unwrap_or_default();
        Ok(Self::model_to_view(row, tag_ids))
    }

    pub async fn create(
        &self,
        input: SaveMediaServerInput,
        actor_user_id: Option<&str>,
    ) -> Result<MediaServerView, CoreError> {
        let (name, base_url) = Self::validate_input(&input)?;
        let token_opt = self.resolve_incoming_token(actor_user_id, &input).await?;
        let machine_id = normalize_machine_id(input.plex_machine_id.as_deref())?;
        let clean_tags: Vec<i64> = input
            .tag_ids
            .iter()
            .map(|t| t.as_i64())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mappings_json = serde_json::to_string(&input.path_mappings)
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Failed serializing path_mappings: {e}")))?;
        let now = Utc::now().fixed_offset();
        let svc = self.clone();

        let saved = self
            .db
            .write_tx(|tx| {
                let name = name.clone();
                let base_url = base_url.clone();
                let token_opt = token_opt.clone();
                let machine_id = machine_id.clone();
                let mappings_json = mappings_json.clone();
                let clean_tags = clean_tags.clone();
                let svc = svc.clone();
                Box::pin(async move {
                    if !clean_tags.is_empty() {
                        let found = tags::Entity::find()
                            .filter(tags::Column::Id.is_in(clean_tags.clone()))
                            .all(tx)
                            .await?
                            .len();
                        if found != clean_tags.len() {
                            return Err(CoreError::validation(
                                "One or more referenced tag IDs do not exist",
                                Some("tag_ids"),
                            ));
                        }
                    }
                    let row = media_servers::ActiveModel {
                        name: Set(name),
                        server_type: Set(input.server_type.as_str().to_string()),
                        base_url: Set(base_url),
                        api_token_enc: Set(None),
                        allow_insecure_tls: Set(input.allow_insecure_tls),
                        enabled: Set(input.enabled),
                        notify_on_import: Set(input.notify_on_import),
                        notify_on_upgrade: Set(input.notify_on_upgrade),
                        notify_on_rename: Set(input.notify_on_rename),
                        notify_on_delete: Set(input.notify_on_delete),
                        path_mappings_json: Set(mappings_json),
                        machine_id: Set(machine_id),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict("A media server with this name already exists".into())
                        } else {
                            CoreError::from(e)
                        }
                    })?;
                    let row = if let Some(tok) = token_opt {
                        let enc = svc.encrypt_token_for_id(row.id, &tok)?;
                        let mut am: media_servers::ActiveModel = row.into();
                        am.api_token_enc = Set(enc);
                        am.update(tx).await?
                    } else {
                        row
                    };
                    if !clean_tags.is_empty() {
                        let links: Vec<media_server_tags::ActiveModel> = clean_tags
                            .iter()
                            .map(|tid| media_server_tags::ActiveModel {
                                media_server_id: Set(row.id),
                                tag_id: Set(*tid),
                            })
                            .collect();
                        media_server_tags::Entity::insert_many(links)
                            .exec(tx)
                            .await?;
                    }
                    Ok::<_, CoreError>(row)
                })
            })
            .await?;

        Ok(Self::model_to_view(
            saved,
            clean_tags.into_iter().map(TagId::new).collect(),
        ))
    }

    pub async fn update(
        &self,
        id: MediaServerId,
        input: SaveMediaServerInput,
        actor_user_id: Option<&str>,
    ) -> Result<MediaServerView, CoreError> {
        let (name, base_url) = Self::validate_input(&input)?;
        let token_opt = self.resolve_incoming_token(actor_user_id, &input).await?;
        let new_token_enc = match token_opt {
            Some(tok) => Some(self.encrypt_token_for_id(id.as_i64(), &tok)?),
            None => None,
        };
        let incoming_machine_id = normalize_machine_id(input.plex_machine_id.as_deref())?;
        let clean_tags: Vec<i64> = input
            .tag_ids
            .iter()
            .map(|t| t.as_i64())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mappings_json = serde_json::to_string(&input.path_mappings)
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Failed serializing path_mappings: {e}")))?;
        let now = Utc::now().fixed_offset();

        let saved = self
            .db
            .write_tx(|tx| {
                let name = name.clone();
                let base_url = base_url.clone();
                let new_token_enc = new_token_enc.clone();
                let incoming_machine_id = incoming_machine_id.clone();
                let mappings_json = mappings_json.clone();
                let clean_tags = clean_tags.clone();
                Box::pin(async move {
                    let existing = media_servers::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("Media server {id} not found")))?;
                    if !clean_tags.is_empty() {
                        let found = tags::Entity::find()
                            .filter(tags::Column::Id.is_in(clean_tags.clone()))
                            .all(tx)
                            .await?
                            .len();
                        if found != clean_tags.len() {
                            return Err(CoreError::validation(
                                "One or more referenced tag IDs do not exist",
                                Some("tag_ids"),
                            ));
                        }
                    }
                    let origin_or_type_changed = !same_url_origin(&existing.base_url, &base_url)
                        || existing.server_type != input.server_type.as_str();
                    let reusing_stored_token = new_token_enc.is_none()
                        && existing
                            .api_token_enc
                            .as_deref()
                            .is_some_and(|s| !s.is_empty());
                    if reusing_stored_token && !same_url_origin(&existing.base_url, &base_url) {
                        return Err(CoreError::validation(
                            "Changing media server base_url origin requires providing a new api_token or clearing it explicitly",
                            Some("api_token"),
                        ));
                    }
                    if reusing_stored_token && existing.server_type != input.server_type.as_str() {
                        return Err(CoreError::validation(
                            "Changing media server type requires providing a new api_token or clearing it explicitly",
                            Some("api_token"),
                        ));
                    }
                    if reusing_stored_token
                        && !existing.allow_insecure_tls
                        && input.allow_insecure_tls
                    {
                        return Err(CoreError::validation(
                            "Enabling allow_insecure_tls requires providing a new api_token or clearing it explicitly",
                            Some("api_token"),
                        ));
                    }
                    let mut am: media_servers::ActiveModel = existing.into();
                    am.name = Set(name);
                    am.server_type = Set(input.server_type.as_str().to_string());
                    am.base_url = Set(base_url);
                    if let Some(enc_opt) = new_token_enc {
                        am.api_token_enc = Set(enc_opt);
                    }
                    if let Some(mid) = incoming_machine_id {
                        am.machine_id = Set(Some(mid));
                    } else if origin_or_type_changed {
                        am.machine_id = Set(None);
                    }
                    am.allow_insecure_tls = Set(input.allow_insecure_tls);
                    am.enabled = Set(input.enabled);
                    am.notify_on_import = Set(input.notify_on_import);
                    am.notify_on_upgrade = Set(input.notify_on_upgrade);
                    am.notify_on_rename = Set(input.notify_on_rename);
                    am.notify_on_delete = Set(input.notify_on_delete);
                    am.path_mappings_json = Set(mappings_json);
                    am.updated_at = Set(now);
                    let row = am.update(tx).await.map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict("A media server with this name already exists".into())
                        } else {
                            CoreError::from(e)
                        }
                    })?;
                    media_server_tags::Entity::delete_many()
                        .filter(media_server_tags::Column::MediaServerId.eq(row.id))
                        .exec(tx)
                        .await?;
                    if !clean_tags.is_empty() {
                        let links: Vec<media_server_tags::ActiveModel> = clean_tags
                            .iter()
                            .map(|tid| media_server_tags::ActiveModel {
                                media_server_id: Set(row.id),
                                tag_id: Set(*tid),
                            })
                            .collect();
                        media_server_tags::Entity::insert_many(links)
                            .exec(tx)
                            .await?;
                    }
                    Ok::<_, CoreError>(row)
                })
            })
            .await?;

        self.section_cache.invalidate(&saved.base_url).await;
        Ok(Self::model_to_view(
            saved,
            clean_tags.into_iter().map(TagId::new).collect(),
        ))
    }

    pub async fn delete(&self, id: MediaServerId) -> Result<(), CoreError> {
        let deleted_url = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let Some(existing) = media_servers::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Ok::<Option<String>, CoreError>(None);
                    };
                    let url = existing.base_url;
                    media_servers::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await?;
                    Ok::<Option<String>, CoreError>(Some(url))
                })
            })
            .await?;
        let Some(url) = deleted_url else {
            return Err(CoreError::NotFound(format!("Media server {id} not found")));
        };
        self.section_cache.invalidate(&url).await;
        Ok(())
    }

    pub async fn test_connection(&self, id: MediaServerId) -> Result<MediaServerTestResult, CoreError> {
        let row = media_servers::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Media server {id} not found")))?;
        let client_id = self.instance_client_id().await?;
        let client = self.build_client(&row, client_id)?;
        let res = client.test().await;
        let now = Utc::now().fixed_offset();

        match res {
            Ok(info) => {
                let sname = info.server_name.clone();
                let sver = info.server_version.clone();
                let machine_id = info
                    .machine_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && s.chars().count() <= 128)
                    .map(str::to_string);
                if let Err(db_err) = self
                    .db
                    .write_tx(|tx| {
                        let sname = sname.clone();
                        let sver = sver.clone();
                        let machine_id = machine_id.clone();
                        Box::pin(async move {
                            if let Some(m) = media_servers::Entity::find_by_id(id.as_i64()).one(tx).await? {
                                let mut am: media_servers::ActiveModel = m.into();
                                am.server_name = Set(Some(sname));
                                am.server_version = Set(Some(sver));
                                if let Some(mid) = machine_id {
                                    am.machine_id = Set(Some(mid));
                                }
                                am.last_status = Set(Some("ok".to_string()));
                                am.last_error = Set(None);
                                am.last_synced_at = Set(Some(now));
                                am.updated_at = Set(now);
                                am.update(tx).await?;
                            }
                            Ok::<(), CoreError>(())
                        })
                    })
                    .await
                {
                    tracing::warn!(
                        media_server_id = id.as_i64(),
                        error = %db_err,
                        "Failed to persist media server test success status"
                    );
                }
                Ok(info)
            }
            Err(err) => {
                let safe_err = redact_urls_in_text(&err.to_string());
                if let Err(db_err) = self
                    .db
                    .write_tx(|tx| {
                        let safe_err = safe_err.clone();
                        Box::pin(async move {
                            if let Some(m) = media_servers::Entity::find_by_id(id.as_i64()).one(tx).await? {
                                let mut am: media_servers::ActiveModel = m.into();
                                am.last_status = Set(Some("error".to_string()));
                                am.last_error = Set(Some(safe_err));
                                am.updated_at = Set(now);
                                am.update(tx).await?;
                            }
                            Ok::<(), CoreError>(())
                        })
                    })
                    .await
                {
                    tracing::warn!(
                        media_server_id = id.as_i64(),
                        error = %db_err,
                        "Failed to persist media server test error status"
                    );
                }
                Err(CoreError::External(safe_err))
            }
        }
    }

    pub async fn test_unsaved(
        &self,
        input: SaveMediaServerInput,
        existing_id: Option<MediaServerId>,
        actor_user_id: Option<&str>,
    ) -> Result<MediaServerTestResult, CoreError> {
        let (_name, base_url) = Self::validate_input(&input)?;
        let resolved_incoming = self
            .resolve_incoming_token(actor_user_id, &input)
            .await?
            .filter(|s| !s.is_empty());

        let token = match (resolved_incoming, existing_id) {
            (Some(tok), _) => SecretString::from(tok),
            (None, Some(id)) => {
                let existing = media_servers::Entity::find_by_id(id.as_i64())
                    .one(self.db.read().conn())
                    .await?
                    .ok_or_else(|| CoreError::NotFound(format!("Media server {id} not found")))?;
                let has_stored_token = existing
                    .api_token_enc
                    .as_deref()
                    .is_some_and(|s| !s.is_empty());
                if has_stored_token && !same_url_origin(&existing.base_url, &base_url) {
                    return Err(CoreError::validation(
                        "Changing media server base_url origin requires providing a new api_token",
                        Some("api_token"),
                    ));
                }
                if has_stored_token && existing.server_type != input.server_type.as_str() {
                    return Err(CoreError::validation(
                        "Testing media server with a different server_type requires providing a new api_token",
                        Some("api_token"),
                    ));
                }
                if has_stored_token && !existing.allow_insecure_tls && input.allow_insecure_tls {
                    return Err(CoreError::validation(
                        "Enabling allow_insecure_tls requires providing a new api_token",
                        Some("api_token"),
                    ));
                }
                let stored = self.decrypt_token_for_id(existing.id, existing.api_token_enc.as_deref())?;
                if stored.expose_secret().is_empty() {
                    return Err(CoreError::validation(
                        "API token is required to test connection",
                        Some("api_token"),
                    ));
                }
                stored
            }
            (None, None) => {
                return Err(CoreError::validation(
                    "API token is required to test connection",
                    Some("api_token"),
                ));
            }
        };

        let client_id = self.instance_client_id().await?;
        let client = build_media_server_client(
            MediaServerConfig {
                server_type: input.server_type,
                base_url,
                api_token: token,
                allow_insecure_tls: input.allow_insecure_tls,
                path_mappings: input.path_mappings,
            },
            MediaServerContext::new(self.http.clone(), client_id),
        );
        client
            .test()
            .await
            .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))
    }

    pub async fn refresh_server(
        &self,
        id: MediaServerId,
        path: Option<&str>,
        event: MediaServerEvent,
    ) -> Result<MediaServerRefreshOutcome, CoreError> {
        let row = media_servers::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Media server {id} not found")))?;
        let detailed = self.refresh_row_detailed(&row, path, event, None).await;
        self.persist_refresh_statuses(std::slice::from_ref(&detailed)).await;
        Ok(detailed.outcome)
    }

    pub async fn refresh_all(
        &self,
        path: Option<&str>,
        event: MediaServerEvent,
    ) -> Result<Vec<MediaServerRefreshOutcome>, CoreError> {
        let detailed = self.refresh_all_detailed(path, event, None, None).await?;
        Ok(detailed.into_iter().map(|d| d.outcome).collect())
    }

    async fn refresh_all_detailed(
        &self,
        path: Option<&str>,
        event: MediaServerEvent,
        target_tags: Option<HashSet<i64>>,
        cancel: Option<&CancellationToken>,
    ) -> Result<Vec<DetailedRefreshOutcome>, CoreError> {
        let rows = media_servers::Entity::find()
            .filter(media_servers::Column::Enabled.eq(true))
            .order_by_asc(media_servers::Column::Id)
            .all(self.db.read().conn())
            .await?;
        let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
        let tags_map = self.load_server_tags_map(&ids).await?;

        let target_rows: Vec<(usize, media_servers::Model)> = rows
            .into_iter()
            .filter(|row| path.is_none() || Self::is_subscribed(row, event))
            .filter(|row| {
                let Some(ref t_tags) = target_tags else {
                    return true;
                };
                let Some(srv_tags) = tags_map.get(&row.id).filter(|t| !t.is_empty()) else {
                    return true;
                };
                srv_tags.iter().any(|t| t_tags.contains(&t.as_i64()))
            })
            .enumerate()
            .collect();

        if target_rows.is_empty() {
            return Ok(Vec::new());
        }

        // Fan out outbound HTTP calls with bounded concurrency, then persist all statuses
        // in ONE single batched `write_tx` (avoiding N concurrent writers on SQLite).
        let path_owned = path.map(str::to_string);
        let svc = self.clone();
        let cancel_owned = cancel.cloned();
        let mut indexed_results: Vec<(usize, DetailedRefreshOutcome)> =
            stream::iter(target_rows.into_iter().map(move |(idx, row)| {
                let svc = svc.clone();
                let path_opt = path_owned.clone();
                let cancel_opt = cancel_owned.clone();
                async move {
                    let res = svc
                        .refresh_row_detailed(&row, path_opt.as_deref(), event, cancel_opt.as_ref())
                        .await;
                    (idx, res)
                }
            }))
            .buffer_unordered(MEDIA_SERVER_FANOUT_CONCURRENCY)
            .collect()
            .await;

        indexed_results.sort_by_key(|(idx, _)| *idx);
        let detailed: Vec<DetailedRefreshOutcome> =
            indexed_results.into_iter().map(|(_, res)| res).collect();
        self.persist_refresh_statuses(&detailed).await;
        Ok(detailed)
    }

    fn is_subscribed(row: &media_servers::Model, event: MediaServerEvent) -> bool {
        match event {
            MediaServerEvent::Import => row.notify_on_import,
            MediaServerEvent::Upgrade => row.notify_on_upgrade,
            MediaServerEvent::Rename => row.notify_on_rename,
            MediaServerEvent::Delete => row.notify_on_delete,
        }
    }

    async fn refresh_row_detailed(
        &self,
        row: &media_servers::Model,
        path: Option<&str>,
        event: MediaServerEvent,
        cancel: Option<&CancellationToken>,
    ) -> DetailedRefreshOutcome {
        let server_id = MediaServerId::new(row.id);
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return DetailedRefreshOutcome {
                outcome: MediaServerRefreshOutcome {
                    server_id,
                    server_name: row.name.clone(),
                    ok: false,
                    message: "Media server refresh cancelled".to_string(),
                },
                persist_status: false,
                permanent: false,
                retry_after: None,
            };
        }
        let client_id = match self.instance_client_id().await {
            Ok(id) => id,
            Err(err) => {
                return DetailedRefreshOutcome {
                    outcome: MediaServerRefreshOutcome {
                        server_id,
                        server_name: row.name.clone(),
                        ok: false,
                        message: redact_urls_in_text(&err.to_string()),
                    },
                    persist_status: false,
                    permanent: false,
                    retry_after: None,
                };
            }
        };
        let client = match self.build_client(row, client_id) {
            Ok(c) => c,
            Err(err) => {
                let safe_err = redact_urls_in_text(&err.to_string());
                return DetailedRefreshOutcome {
                    outcome: MediaServerRefreshOutcome {
                        server_id,
                        server_name: row.name.clone(),
                        ok: false,
                        message: safe_err,
                    },
                    persist_status: false,
                    permanent: true,
                    retry_after: None,
                };
            }
        };

        let raw_path = path.map(str::trim).filter(|s| !s.is_empty());
        let req_fut = async {
            if let Some(p) = raw_path {
                client.refresh_path(p, event).await
            } else {
                client.refresh_all().await
            }
        };
        let res = if let Some(tok) = cancel {
            tokio::select! {
                _ = tok.cancelled() => {
                    return DetailedRefreshOutcome {
                        outcome: MediaServerRefreshOutcome {
                            server_id,
                            server_name: row.name.clone(),
                            ok: false,
                            message: "Media server refresh cancelled".to_string(),
                        },
                        persist_status: false,
                        permanent: false,
                        retry_after: None,
                    };
                }
                r = req_fut => r,
            }
        } else {
            req_fut.await
        };

        match res {
            Ok(msg) => DetailedRefreshOutcome {
                outcome: MediaServerRefreshOutcome {
                    server_id,
                    server_name: row.name.clone(),
                    ok: true,
                    message: redact_urls_in_text(&msg),
                },
                persist_status: true,
                permanent: false,
                retry_after: None,
            },
            Err(err) => {
                let (permanent, retry_after) = classify_delivery_error(&err);
                DetailedRefreshOutcome {
                    outcome: MediaServerRefreshOutcome {
                        server_id,
                        server_name: row.name.clone(),
                        ok: false,
                        message: redact_urls_in_text(&err.to_string()),
                    },
                    persist_status: true,
                    permanent,
                    retry_after,
                }
            }
        }
    }

    async fn persist_refresh_statuses(&self, outcomes: &[DetailedRefreshOutcome]) {
        let updates: Vec<(i64, bool, String)> = outcomes
            .iter()
            .filter(|o| o.persist_status)
            .map(|o| (o.outcome.server_id.as_i64(), o.outcome.ok, o.outcome.message.clone()))
            .collect();
        if updates.is_empty() {
            return;
        }
        let now = Utc::now().fixed_offset();
        if let Err(db_err) = self
            .db
            .write_tx(|tx| {
                let updates = updates.clone();
                Box::pin(async move {
                    for (sid, ok, msg) in updates {
                        if let Some(m) = media_servers::Entity::find_by_id(sid).one(tx).await? {
                            let mut am: media_servers::ActiveModel = m.into();
                            if ok {
                                am.last_status = Set(Some("ok".to_string()));
                                am.last_error = Set(None);
                                am.last_synced_at = Set(Some(now));
                            } else {
                                am.last_status = Set(Some("error".to_string()));
                                am.last_error = Set(Some(msg));
                            }
                            am.updated_at = Set(now);
                            am.update(tx).await?;
                        }
                    }
                    Ok::<(), CoreError>(())
                })
            })
            .await
        {
            tracing::warn!(
                count = outcomes.len(),
                error = %db_err,
                "Failed to persist batched media server refresh statuses"
            );
        }
    }

    pub async fn create_plex_pin(&self, user_id: &str) -> Result<PlexPinResponse, CoreError> {
        let client_id = self.instance_client_id().await?;
        create_discovery_pin(
            &self.http,
            &self.plex_discovery,
            user_id,
            &self.plex_api_base,
            &client_id,
        )
        .await
        .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))
    }

    pub async fn poll_plex_pin(
        &self,
        user_id: &str,
        pin_id: i64,
    ) -> Result<PlexDiscoveryPollResponse, CoreError> {
        poll_discovery_pin(&self.http, &self.plex_discovery, user_id, pin_id)
            .await
            .map_err(|e| {
                if let Some(pin_err) = e.downcast_ref::<PlexDiscoveryPinError>() {
                    return match pin_err {
                        PlexDiscoveryPinError::UnknownOrExpired
                        | PlexDiscoveryPinError::AlreadyConsumed => {
                            CoreError::NotFound(pin_err.to_string())
                        }
                        PlexDiscoveryPinError::WrongUser => {
                            CoreError::Forbidden(pin_err.to_string())
                        }
                    };
                }
                CoreError::External(redact_urls_in_text(&e.to_string()))
            })
    }
}

/// Outbox consumer for `OUTBOX_TOPIC_MEDIA_SERVER_REFRESH`.
pub struct MediaServerOutboxHandler {
    service: MediaServerService,
}

impl MediaServerOutboxHandler {
    pub fn new(service: MediaServerService) -> Self {
        Self { service }
    }
}

#[async_trait]
impl OutboxHandler for MediaServerOutboxHandler {
    async fn dispatch(&self, topic: &str, payload: &Value) -> Result<(), anyhow::Error> {
        let cancel = CancellationToken::new();
        self.dispatch_with_cancel(topic, payload, &cancel).await
    }

    async fn dispatch_with_cancel(
        &self,
        topic: &str,
        payload: &Value,
        cancel: &CancellationToken,
    ) -> Result<(), anyhow::Error> {
        if topic != OUTBOX_TOPIC_MEDIA_SERVER_REFRESH {
            return Ok(());
        }
        if cancel.is_cancelled() {
            return Err(OutboxDispatchError::transient("Media server refresh cancelled", None).into());
        }
        let path = payload.get("path").and_then(Value::as_str);
        let event = match payload
            .get("event")
            .and_then(Value::as_str)
            .unwrap_or("import")
        {
            "upgrade" | "on_upgrade" => MediaServerEvent::Upgrade,
            "rename" | "on_rename" => MediaServerEvent::Rename,
            "delete" | "on_delete" => MediaServerEvent::Delete,
            _ => MediaServerEvent::Import,
        };
        let target_server_id = payload
            .get("server_id")
            .and_then(Value::as_i64)
            .map(MediaServerId::new);

        if let Some(sid) = target_server_id {
            let row = media_servers::Entity::find_by_id(sid.as_i64())
                .one(self.service.db.read().conn())
                .await?;
            let Some(row) = row else {
                return Ok(());
            };
            if !row.enabled || (path.is_some() && !MediaServerService::is_subscribed(&row, event)) {
                return Ok(());
            }
            let detailed = self
                .service
                .refresh_row_detailed(&row, path, event, Some(cancel))
                .await;
            self.service
                .persist_refresh_statuses(std::slice::from_ref(&detailed))
                .await;
            if !detailed.outcome.ok {
                let msg = format!(
                    "Media server refresh failed: {}: {}",
                    detailed.outcome.server_name, detailed.outcome.message
                );
                if detailed.permanent {
                    return Err(OutboxDispatchError::permanent(msg).into());
                }
                return Err(OutboxDispatchError::transient(msg, detailed.retry_after).into());
            }
            return Ok(());
        }

        let target_tags = self
            .service
            .load_refresh_target_tags(
                payload.get("version_target_id").and_then(Value::as_i64),
                payload.get("media_item_id").and_then(Value::as_i64),
            )
            .await?;
        let detailed = self
            .service
            .refresh_all_detailed(path, event, target_tags, Some(cancel))
            .await?;
        let succeeded = detailed.iter().filter(|d| d.outcome.ok).count();
        let failed: Vec<&DetailedRefreshOutcome> =
            detailed.iter().filter(|d| !d.outcome.ok).collect();
        if failed.is_empty() {
            return Ok(());
        }

        // On partial failure, enqueue targeted per-server retries for transiently failed
        // servers and record dead-letter rows for permanently failed servers so nothing is dropped.
        if succeeded > 0 {
            let transient_failed_ids: Vec<i64> = failed
                .iter()
                .filter(|d| !d.permanent)
                .map(|d| d.outcome.server_id.as_i64())
                .collect();
            let permanent_failed: Vec<(i64, String)> = failed
                .iter()
                .filter(|d| d.permanent)
                .map(|d| {
                    (
                        d.outcome.server_id.as_i64(),
                        marquee_integrations::http::redact_secrets_in_text(&format!(
                            "{}: {}",
                            d.outcome.server_name, d.outcome.message
                        )),
                    )
                })
                .collect();
            if !transient_failed_ids.is_empty() || !permanent_failed.is_empty() {
                let base_payload = payload.clone();
                let now = Utc::now().fixed_offset();
                self.service
                    .db
                    .write_tx(|tx| {
                        let failed_ids = transient_failed_ids.clone();
                        let perm_failed = permanent_failed.clone();
                        let base_payload = base_payload.clone();
                        Box::pin(async move {
                            for sid in failed_ids {
                                let mut targeted = base_payload.clone();
                                if let Some(obj) = targeted.as_object_mut() {
                                    obj.insert("server_id".to_string(), Value::from(sid));
                                }
                                crate::outbox::OutboxDispatcher::enqueue_in_tx(
                                    tx,
                                    crate::outbox::OutboxEventInput {
                                        topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                                        dedup_key: None,
                                        payload: targeted,
                                    },
                                )
                                .await?;
                            }
                            for (sid, err_msg) in perm_failed {
                                let mut targeted = base_payload.clone();
                                if let Some(obj) = targeted.as_object_mut() {
                                    obj.insert("server_id".to_string(), Value::from(sid));
                                }
                                let payload_json = serde_json::to_string(&targeted)
                                    .unwrap_or_else(|_| "{}".to_string());
                                marquee_db::entities::outbox_events::ActiveModel {
                                    topic: Set(OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string()),
                                    dedup_key: Set(None),
                                    payload_json: Set(payload_json),
                                    state: Set(marquee_domain::OutboxState::Dead
                                        .as_str()
                                        .to_string()),
                                    attempts: Set(1),
                                    next_attempt_at: Set(now),
                                    leased_until: Set(None),
                                    last_error: Set(Some(err_msg)),
                                    created_at: Set(now),
                                    ..Default::default()
                                }
                                .insert(tx)
                                .await?;
                            }
                            Ok::<(), CoreError>(())
                        })
                    })
                    .await?;
            }
            return Ok(());
        }

        let failures: Vec<String> = failed
            .iter()
            .map(|d| format!("{}: {}", d.outcome.server_name, d.outcome.message))
            .collect();
        let msg = format!("Media server refresh failed: {}", failures.join("; "));
        let all_permanent = failed.iter().all(|d| d.permanent);
        if all_permanent {
            return Err(OutboxDispatchError::permanent(msg).into());
        }
        let max_retry_after = failed.iter().filter_map(|d| d.retry_after).max();
        Err(OutboxDispatchError::transient(msg, max_retry_after).into())
    }
}

fn normalize_machine_id(raw: Option<&str>) -> Result<Option<String>, CoreError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.chars().count() > 128 || trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "machine_id must be 1..128 non-control characters",
            Some("plex_machine_id"),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

fn validate_path_mappings(mappings: &[PathMapping]) -> Result<(), CoreError> {
    if mappings.len() > MAX_PATH_MAPPINGS {
        return Err(CoreError::validation(
            format!("Cannot configure more than {MAX_PATH_MAPPINGS} path mappings"),
            Some("path_mappings"),
        ));
    }
    for mapping in mappings {
        for (label, raw) in [
            ("local_prefix", mapping.local_prefix.trim()),
            ("remote_prefix", mapping.remote_prefix.trim()),
        ] {
            if raw.is_empty()
                || raw.chars().count() > 512
                || raw.chars().any(char::is_control)
                || raw.split(['/', '\\']).any(|seg| seg == "..")
            {
                return Err(CoreError::validation(
                    format!(
                        "path_mappings.{label} must be 1..512 non-control characters without '..'"
                    ),
                    Some("path_mappings"),
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_path_mappings_rejects_control_chars_and_traversal() {
        assert!(validate_path_mappings(&[PathMapping {
            local_prefix: "/data/movies".to_string(),
            remote_prefix: "/media/movies".to_string(),
        }])
        .is_ok());
        assert!(validate_path_mappings(&[PathMapping {
            local_prefix: "/data/../etc".to_string(),
            remote_prefix: "/media".to_string(),
        }])
        .is_err());
        assert!(validate_path_mappings(&[PathMapping {
            local_prefix: "/data\nmovies".to_string(),
            remote_prefix: "/media".to_string(),
        }])
        .is_err());
    }

    #[tokio::test]
    async fn persist_refresh_statuses_batches_updates_in_single_tx_and_classifies_errors() {
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("ms_batch.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let key = Arc::new(crate::crypto::SecretKey::ephemeral_for_tests());
        let svc = MediaServerService::new(pools.clone(), key, HttpClientFactory::new_default());

        let s1 = svc
            .create(
                SaveMediaServerInput {
                    name: "Plex 1".to_string(),
                    server_type: MediaServerType::Plex,
                    base_url: "http://plex1.local:32400".to_string(),
                    api_token: Some("tok1".to_string()),
                    plex_discovery_token: None,
                    plex_machine_id: None,
                    allow_insecure_tls: false,
                    enabled: true,
                    notify_on_import: true,
                    notify_on_upgrade: true,
                    notify_on_rename: true,
                    notify_on_delete: true,
                    tag_ids: vec![],
                    path_mappings: vec![],
                },
                None,
            )
            .await
            .unwrap();
        let s2 = svc
            .create(
                SaveMediaServerInput {
                    name: "Jellyfin 2".to_string(),
                    server_type: MediaServerType::Jellyfin,
                    base_url: "http://jf2.local:8096".to_string(),
                    api_token: Some("tok2".to_string()),
                    plex_discovery_token: None,
                    plex_machine_id: None,
                    allow_insecure_tls: false,
                    enabled: true,
                    notify_on_import: true,
                    notify_on_upgrade: true,
                    notify_on_rename: true,
                    notify_on_delete: true,
                    tag_ids: vec![],
                    path_mappings: vec![],
                },
                None,
            )
            .await
            .unwrap();

        svc.persist_refresh_statuses(&[
            DetailedRefreshOutcome {
                outcome: MediaServerRefreshOutcome {
                    server_id: s1.id,
                    server_name: s1.name.clone(),
                    ok: true,
                    message: "ok".to_string(),
                },
                persist_status: true,
                permanent: false,
                retry_after: None,
            },
            DetailedRefreshOutcome {
                outcome: MediaServerRefreshOutcome {
                    server_id: s2.id,
                    server_name: s2.name.clone(),
                    ok: false,
                    message: "HTTP 401 Unauthorized".to_string(),
                },
                persist_status: true,
                permanent: true,
                retry_after: None,
            },
        ])
        .await;

        let v1 = svc.get(s1.id).await.unwrap();
        let v2 = svc.get(s2.id).await.unwrap();
        assert_eq!(v1.last_status.as_deref(), Some("ok"));
        assert!(v1.last_error.is_none());
        assert_eq!(v2.last_status.as_deref(), Some("error"));
        assert_eq!(v2.last_error.as_deref(), Some("HTTP 401 Unauthorized"));

        let perm_err: anyhow::Error = ClassifiedHttpError::permanent("HTTP 401").into();
        assert_eq!(classify_delivery_error(&perm_err), (true, None));
        let trans_err: anyhow::Error =
            ClassifiedHttpError::transient("HTTP 429", Some(StdDuration::from_secs(45))).into();
        assert_eq!(
            classify_delivery_error(&trans_err),
            (false, Some(StdDuration::from_secs(45)))
        );
    }
}
