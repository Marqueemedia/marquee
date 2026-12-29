//! Media server CRUD, token encryption, validation, and adapter construction.
//!
//! Owns `list`, `get`, `create`, `update`, `delete`, input/origin validation, and per-row AEAD
//! encryption helpers on [`MediaServerService`]. Does *not* own connectivity tests / Plex PIN
//! discovery (`testing.rs`) or outbox refresh fan-out (`refresh.rs`).
//! Invariants: `update`/`delete` lock rows with `lock_exclusive_pg`; `update` invalidates both
//! old and new `base_url` entries in `section_cache`.

use std::collections::{BTreeSet, HashMap};
use std::str::FromStr;

use chrono::Utc;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set};
use secrecy::{ExposeSecret, SecretString};

use marquee_db::{
    PgLockExt,
    entities::{media_server_tags, media_servers, tags},
};
use marquee_domain::{MediaServerId, MediaServerType, TagId};
use marquee_integrations::http::{same_url_origin, validate_base_url};
use marquee_integrations::media_servers::{
    MediaServerClient, MediaServerConfig, MediaServerContext, PathMapping,
    build_media_server_client, media_server_capabilities,
};

use crate::error::{CoreError, is_unique_violation};

use super::MediaServerService;
use super::types::{
    MediaServerView, SaveMediaServerInput, decrypt_media_server_token, media_server_row_aad,
    normalize_machine_id, validate_path_mappings,
};

impl MediaServerService {
    pub(super) fn model_to_view(row: media_servers::Model, tag_ids: Vec<TagId>) -> MediaServerView {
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

    pub(super) fn validate_input(input: &SaveMediaServerInput) -> Result<(String, String), CoreError> {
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

    pub(super) async fn resolve_incoming_token(
        &self,
        actor_user_id: Option<&str>,
        input: &SaveMediaServerInput,
    ) -> Result<Option<SecretString>, CoreError> {
        if let Some(ref raw) = input.api_token {
            return Ok(Some(SecretString::from(raw.expose_secret().trim().to_string())));
        }
        if let Some(disc_tok) = input
            .plex_discovery_token
            .as_ref()
            .map(|s| s.expose_secret().trim())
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
            return Ok(Some(SecretString::from(resolved)));
        }
        Ok(None)
    }

    fn encrypt_token_for_id(&self, id: i64, token: &str) -> Result<Option<String>, CoreError> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let aad = media_server_row_aad(id);
        let enc = self.secret_key.encrypt_with_aad(trimmed, &aad)?;
        Ok(Some(enc))
    }

    pub(super) fn decrypt_token_for_id(
        &self,
        id: i64,
        enc: Option<&str>,
    ) -> Result<SecretString, CoreError> {
        decrypt_media_server_token(&self.secret_key, id, enc)
    }

    pub(super) fn build_client(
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

    /// Returns enabled media server clients (with decrypted tokens encapsulated inside the adapter)
    /// so sidecars such as `retention/` never read `api_token_enc` or `secret_key` directly.
    pub(crate) async fn enabled_clients(
        &self,
    ) -> Result<Vec<(i64, MediaServerType, String, Box<dyn MediaServerClient>)>, CoreError> {
        let rows = media_servers::Entity::find()
            .filter(media_servers::Column::Enabled.eq(true))
            .order_by_asc(media_servers::Column::Id)
            .all(self.db.read().conn())
            .await?;
        let client_id = self.instance_client_id().await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let Ok(server_type) = MediaServerType::from_str(&row.server_type) else {
                continue;
            };
            match self.build_client(&row, client_id.clone()) {
                Ok(client) => out.push((row.id, server_type, row.base_url, client)),
                Err(err) => {
                    tracing::warn!(
                        server_id = row.id,
                        error = %err,
                        "skipping enabled media server with unusable credentials"
                    );
                }
            }
        }
        Ok(out)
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
        let mappings_json = serde_json::to_string(&input.path_mappings).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("Failed serializing path_mappings: {e}"))
        })?;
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
                        let enc = svc.encrypt_token_for_id(row.id, tok.expose_secret())?;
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
            Some(tok) => Some(self.encrypt_token_for_id(id.as_i64(), tok.expose_secret())?),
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
        let mappings_json = serde_json::to_string(&input.path_mappings).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("Failed serializing path_mappings: {e}"))
        })?;
        let now = Utc::now().fixed_offset();

        let (saved, old_base_url) = self
            .db
            .write_tx_retry(|tx| {
                let name = name.clone();
                let base_url = base_url.clone();
                let new_token_enc = new_token_enc.clone();
                let incoming_machine_id = incoming_machine_id.clone();
                let mappings_json = mappings_json.clone();
                let clean_tags = clean_tags.clone();
                Box::pin(async move {
                    let existing = media_servers::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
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
                    let old_base_url = existing.base_url.clone();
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
                    {
                        use sea_orm::sea_query::OnConflict;
                        let existing_tags: std::collections::BTreeSet<i64> =
                            media_server_tags::Entity::find()
                                .select_only()
                                .column(media_server_tags::Column::TagId)
                                .filter(media_server_tags::Column::MediaServerId.eq(row.id))
                                .into_tuple::<i64>()
                                .all(tx)
                                .await?
                                .into_iter()
                                .collect();
                        let desired_tags: std::collections::BTreeSet<i64> =
                            clean_tags.iter().copied().collect();
                        let removed: Vec<i64> =
                            existing_tags.difference(&desired_tags).copied().collect();
                        for chunk in removed.chunks(400) {
                            media_server_tags::Entity::delete_many()
                                .filter(media_server_tags::Column::MediaServerId.eq(row.id))
                                .filter(media_server_tags::Column::TagId.is_in(chunk.to_vec()))
                                .exec(tx)
                                .await?;
                        }
                        let added: Vec<media_server_tags::ActiveModel> = desired_tags
                            .difference(&existing_tags)
                            .copied()
                            .map(|tid| media_server_tags::ActiveModel {
                                media_server_id: Set(row.id),
                                tag_id: Set(tid),
                            })
                            .collect();
                        for chunk in added.chunks(400) {
                            match media_server_tags::Entity::insert_many(chunk.to_vec())
                                .on_conflict(
                                    OnConflict::columns([
                                        media_server_tags::Column::MediaServerId,
                                        media_server_tags::Column::TagId,
                                    ])
                                    .do_nothing()
                                    .to_owned(),
                                )
                                .exec(tx)
                                .await
                            {
                                Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
                                Err(e) => return Err(e.into()),
                            }
                        }
                    }
                    Ok::<_, CoreError>((row, old_base_url))
                })
            })
            .await?;

        if old_base_url != saved.base_url {
            self.section_cache.invalidate(&old_base_url).await;
        }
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
                        .lock_exclusive_pg(tx)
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
}
