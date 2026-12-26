//! Media server integration orchestration, encrypted token storage, and Plex PIN discovery.
//!
//! Owns `MediaServerService` CRUD over `media_servers`, per-row AEAD encryption of API tokens,
//! Plex PIN discovery coordination, and connection tests; re-exports DTOs (`types`) and outbox
//! refresh fan-out (`refresh`). Does *not* own provider HTTP protocol quirks
//! (`marquee-integrations::media_servers`) or external user federation (`external_auth/`).
//! Invariants: all outbound media server HTTP calls run outside DB write transactions; all targets
//! use `build_media_server_client(...)` with persistent `auth.plex_client_id` from `ConfigStore`.

mod refresh;
mod types;

pub use refresh::MediaServerOutboxHandler;
pub(crate) use types::{
    MEDIA_SERVER_TOKEN_AAD, MediaServerConnectionInfo, media_server_row_aad,
};
pub use types::{MediaServerRefreshOutcome, MediaServerView, SaveMediaServerInput};

use std::collections::{BTreeSet, HashMap};
use std::str::FromStr;
use std::sync::Arc;

use chrono::Utc;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use secrecy::{ExposeSecret, SecretString};

use marquee_db::{
    DbPools,
    entities::{media_server_tags, media_servers, tags},
};
use marquee_domain::{MediaServerId, MediaServerType, TagId};
use marquee_integrations::http::{
    HttpClientFactory, redact_urls_in_text, same_url_origin, validate_base_url,
};
use marquee_integrations::media_servers::{
    MediaServerClient, MediaServerConfig, MediaServerContext, MediaServerSectionCache,
    MediaServerTestResult, PathMapping, PlexDiscoveryStore, build_media_server_client,
    media_server_capabilities,
    plex_discovery::{
        PlexDiscoveryPinError, PlexDiscoveryPollResponse, PlexPinResponse, create_discovery_pin,
        poll_discovery_pin,
    },
};

use crate::config_store::ConfigStore;
use crate::error::{CoreError, is_unique_violation};

use types::{decrypt_media_server_token, normalize_machine_id, validate_path_mappings};

const DEFAULT_PLEX_API_BASE: &str = "https://plex.tv";

#[derive(Clone)]
pub struct MediaServerService {
    pub(super) db: DbPools,
    pub(super) secret_key: Arc<crate::crypto::SecretKey>,
    pub(super) http: HttpClientFactory,
    config_store: Option<ConfigStore>,
    plex_discovery: PlexDiscoveryStore,
    pub(super) section_cache: MediaServerSectionCache,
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

    pub(super) async fn instance_client_id(&self) -> Result<String, CoreError> {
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

    pub(super) async fn load_server_tags_map(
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

