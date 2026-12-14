use std::str::FromStr;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use marquee_db::{DbPools, entities::media_servers};
use marquee_domain::{MediaServerId, MediaServerType};
use marquee_integrations::http::{
    HttpClientFactory, redact_urls_in_text, same_url_origin, validate_base_url,
};
use marquee_integrations::media_servers::{
    HttpMediaServerClient, MediaServerClient, MediaServerEvent, MediaServerTestResult, PathMapping,
    PlexDiscoveryStore,
    plex_discovery::{
        PlexDiscoveryPollResponse, PlexPinResponse, create_discovery_pin, poll_discovery_pin,
    },
};

use crate::error::{CoreError, is_unique_violation};
use crate::media_fs::OUTBOX_TOPIC_MEDIA_SERVER_REFRESH;
use crate::outbox::OutboxHandler;

const MEDIA_SERVER_TOKEN_AAD: &[u8] = b"marquee:media_server:api_token";
const DEFAULT_PLEX_API_BASE: &str = "https://plex.tv";
const MAX_PATH_MAPPINGS: usize = 64;

pub(crate) fn media_server_row_aad(id: i64) -> Vec<u8> {
    format!("media_servers:{id}:api_token").into_bytes()
}

/// Decrypt a persisted `media_servers.api_token_enc` ciphertext using per-row AAD, falling back
/// to the legacy static AAD for rows encrypted prior to per-row AAD hardening.
pub(crate) fn decrypt_media_server_token(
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
    pub path_mappings: Vec<PathMapping>,
    pub server_name: Option<String>,
    pub server_version: Option<String>,
    pub last_status: Option<String>,
    pub last_error: Option<String>,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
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
    pub path_mappings: Vec<PathMapping>,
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

#[derive(Clone)]
pub struct MediaServerService {
    db: DbPools,
    secret_key: Arc<crate::crypto::SecretKey>,
    http: HttpClientFactory,
    plex_discovery: PlexDiscoveryStore,
    plex_client_id: String,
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
            plex_discovery: PlexDiscoveryStore::new(),
            plex_client_id: format!("marquee-{}", Uuid::new_v4()),
            plex_api_base: DEFAULT_PLEX_API_BASE.to_string(),
        }
    }

    pub fn with_plex_api_base(mut self, base: impl Into<String>) -> Self {
        self.plex_api_base = base.into().trim_end_matches('/').to_string();
        self
    }

    pub fn plex_discovery(&self) -> &PlexDiscoveryStore {
        &self.plex_discovery
    }

    fn model_to_view(row: media_servers::Model) -> MediaServerView {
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
            path_mappings,
            server_name: row.server_name,
            server_version: row.server_version,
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
            if input.server_type != MediaServerType::Plex {
                return Err(CoreError::validation(
                    "plex_discovery_token can only be used with Plex media servers",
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

    fn build_client(&self, row: &media_servers::Model) -> Result<HttpMediaServerClient, CoreError> {
        let server_type = MediaServerType::from_str(&row.server_type)
            .map_err(|e| CoreError::Internal(anyhow::anyhow!(e.to_string())))?;
        let api_token = self.decrypt_token_for_id(row.id, row.api_token_enc.as_deref())?;
        let path_mappings: Vec<PathMapping> =
            serde_json::from_str(&row.path_mappings_json).unwrap_or_default();
        Ok(HttpMediaServerClient {
            http: self.http.clone(),
            server_type,
            base_url: row.base_url.clone(),
            api_token,
            allow_insecure_tls: row.allow_insecure_tls,
            path_mappings,
        })
    }

    pub async fn list(&self) -> Result<Vec<MediaServerView>, CoreError> {
        let rows = media_servers::Entity::find()
            .order_by_asc(media_servers::Column::Name)
            .all(self.db.read().conn())
            .await?;
        Ok(rows.into_iter().map(Self::model_to_view).collect())
    }

    pub async fn get(&self, id: MediaServerId) -> Result<MediaServerView, CoreError> {
        let row = media_servers::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Media server {id} not found")))?;
        Ok(Self::model_to_view(row))
    }

    pub async fn create(
        &self,
        input: SaveMediaServerInput,
        actor_user_id: Option<&str>,
    ) -> Result<MediaServerView, CoreError> {
        let (name, base_url) = Self::validate_input(&input)?;
        let token_opt = self.resolve_incoming_token(actor_user_id, &input).await?;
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
                let mappings_json = mappings_json.clone();
                let svc = svc.clone();
                Box::pin(async move {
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
                    Ok::<_, CoreError>(row)
                })
            })
            .await?;

        Ok(Self::model_to_view(saved))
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
        let mappings_json = serde_json::to_string(&input.path_mappings)
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Failed serializing path_mappings: {e}")))?;
        let now = Utc::now().fixed_offset();

        let saved = self
            .db
            .write_tx(|tx| {
                let name = name.clone();
                let base_url = base_url.clone();
                let new_token_enc = new_token_enc.clone();
                let mappings_json = mappings_json.clone();
                Box::pin(async move {
                    let existing = media_servers::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("Media server {id} not found")))?;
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
                    Ok::<_, CoreError>(row)
                })
            })
            .await?;

        Ok(Self::model_to_view(saved))
    }

    pub async fn delete(&self, id: MediaServerId) -> Result<(), CoreError> {
        let deleted = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let res = media_servers::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await?;
                    Ok::<u64, CoreError>(res.rows_affected)
                })
            })
            .await?;
        if deleted == 0 {
            return Err(CoreError::NotFound(format!("Media server {id} not found")));
        }
        Ok(())
    }

    pub async fn test_connection(&self, id: MediaServerId) -> Result<MediaServerTestResult, CoreError> {
        let row = media_servers::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Media server {id} not found")))?;
        let client = self.build_client(&row)?;
        let res = client.test().await;
        let now = Utc::now().fixed_offset();

        match res {
            Ok(info) => {
                let sname = info.server_name.clone();
                let sver = info.server_version.clone();
                if let Err(db_err) = self
                    .db
                    .write_tx(|tx| {
                        let sname = sname.clone();
                        let sver = sver.clone();
                        Box::pin(async move {
                            if let Some(m) = media_servers::Entity::find_by_id(id.as_i64()).one(tx).await? {
                                let mut am: media_servers::ActiveModel = m.into();
                                am.server_name = Set(Some(sname));
                                am.server_version = Set(Some(sver));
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

        let client = HttpMediaServerClient {
            http: self.http.clone(),
            server_type: input.server_type,
            base_url,
            api_token: token,
            allow_insecure_tls: input.allow_insecure_tls,
            path_mappings: input.path_mappings,
        };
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
        self.refresh_row(&row, path, event).await
    }

    pub async fn refresh_all(
        &self,
        path: Option<&str>,
        event: MediaServerEvent,
    ) -> Result<Vec<MediaServerRefreshOutcome>, CoreError> {
        let rows = media_servers::Entity::find()
            .filter(media_servers::Column::Enabled.eq(true))
            .order_by_asc(media_servers::Column::Id)
            .all(self.db.read().conn())
            .await?;

        let mut outcomes = Vec::new();
        for row in rows {
            if path.is_some() && !Self::is_subscribed(&row, event) {
                continue;
            }
            outcomes.push(self.refresh_row(&row, path, event).await?);
        }
        Ok(outcomes)
    }

    fn is_subscribed(row: &media_servers::Model, event: MediaServerEvent) -> bool {
        match event {
            MediaServerEvent::Import => row.notify_on_import,
            MediaServerEvent::Upgrade => row.notify_on_upgrade,
            MediaServerEvent::Rename => row.notify_on_rename,
            MediaServerEvent::Delete => row.notify_on_delete,
        }
    }

    async fn refresh_row(
        &self,
        row: &media_servers::Model,
        path: Option<&str>,
        event: MediaServerEvent,
    ) -> Result<MediaServerRefreshOutcome, CoreError> {
        let server_id = MediaServerId::new(row.id);
        let client = match self.build_client(row) {
            Ok(c) => c,
            Err(err) => {
                let safe_err = redact_urls_in_text(&err.to_string());
                return Ok(MediaServerRefreshOutcome {
                    server_id,
                    server_name: row.name.clone(),
                    ok: false,
                    message: safe_err,
                });
            }
        };
        let res = match path {
            Some(p) if !p.trim().is_empty() => client.refresh_path(p, event).await,
            _ => client.refresh_all().await,
        };
        let now = Utc::now().fixed_offset();

        match res {
            Ok(msg) => {
                let safe_msg = redact_urls_in_text(&msg);
                if let Err(db_err) = self
                    .db
                    .write_tx(|tx| {
                        Box::pin(async move {
                            if let Some(m) =
                                media_servers::Entity::find_by_id(server_id.as_i64()).one(tx).await?
                            {
                                let mut am: media_servers::ActiveModel = m.into();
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
                        media_server_id = server_id.as_i64(),
                        error = %db_err,
                        "Failed to persist media server refresh success status"
                    );
                }
                Ok(MediaServerRefreshOutcome {
                    server_id,
                    server_name: row.name.clone(),
                    ok: true,
                    message: safe_msg,
                })
            }
            Err(err) => {
                let safe_err = redact_urls_in_text(&err.to_string());
                if let Err(db_err) = self
                    .db
                    .write_tx(|tx| {
                        let safe_err = safe_err.clone();
                        Box::pin(async move {
                            if let Some(m) =
                                media_servers::Entity::find_by_id(server_id.as_i64()).one(tx).await?
                            {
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
                        media_server_id = server_id.as_i64(),
                        error = %db_err,
                        "Failed to persist media server refresh error status"
                    );
                }
                Ok(MediaServerRefreshOutcome {
                    server_id,
                    server_name: row.name.clone(),
                    ok: false,
                    message: safe_err,
                })
            }
        }
    }

    pub async fn create_plex_pin(&self, user_id: &str) -> Result<PlexPinResponse, CoreError> {
        create_discovery_pin(
            &self.http,
            &self.plex_discovery,
            user_id,
            &self.plex_api_base,
            &self.plex_client_id,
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
            .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))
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
        if topic != OUTBOX_TOPIC_MEDIA_SERVER_REFRESH {
            return Ok(());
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
            let outcome = self.service.refresh_row(&row, path, event).await?;
            if !outcome.ok {
                anyhow::bail!(
                    "Media server refresh failed: {}: {}",
                    outcome.server_name,
                    outcome.message
                );
            }
            return Ok(());
        }

        let outcomes = self.service.refresh_all(path, event).await?;
        let succeeded = outcomes.iter().filter(|o| o.ok).count();
        let failed: Vec<&MediaServerRefreshOutcome> = outcomes.iter().filter(|o| !o.ok).collect();
        if failed.is_empty() {
            return Ok(());
        }

        // On partial failure, enqueue targeted per-server retries so already-succeeded servers
        // are not re-refreshed on backoff retry.
        if succeeded > 0 {
            let failed_ids: Vec<i64> = failed.iter().map(|o| o.server_id.as_i64()).collect();
            let base_payload = payload.clone();
            self.service
                .db
                .write_tx(|tx| {
                    let failed_ids = failed_ids.clone();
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
                        Ok::<(), CoreError>(())
                    })
                })
                .await?;
            return Ok(());
        }

        let failures: Vec<String> = failed
            .iter()
            .map(|o| format!("{}: {}", o.server_name, o.message))
            .collect();
        anyhow::bail!("Media server refresh failed: {}", failures.join("; "));
    }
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
}
