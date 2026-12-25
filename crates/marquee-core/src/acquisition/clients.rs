//! Download client and remote path mapping CRUD, secret encryption, and connection testing.
//!
//! Owns `download_clients`, `download_client_tags`, and `remote_path_mappings` persistence and
//! client adapter construction on `AcquisitionService`. Does *not* own wire adapters
//! (`marquee-integrations::downloads`) or queue polling (`acquisition::cdh`).
//! Invariants: encrypts secrets with per-row AAD, enforces same-origin on credential reuse, and runs HTTP tests outside write TXs.

use marquee_db::PgLockExt;
use std::collections::HashMap;

use chrono::Utc;
use marquee_db::entities::{
    download_client_tags, download_clients, remote_path_mappings, tracked_downloads,
};
use marquee_domain::{DownloadClientId, DownloadClientType, RemotePathMappingId, TagId};
use marquee_integrations::downloads::{
    ClientConnection, ClientTestResult, DownloadClient, RemotePathMappingRule,
    build_download_client, client_capabilities, client_protocol,
};
use marquee_integrations::http::{redact_urls_in_text, same_url_origin};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, Set,
};
use secrecy::ExposeSecret;

use crate::error::{CoreError, is_foreign_key_violation, is_unique_violation};

use super::types::{
    DownloadClientView, RemotePathMappingView, SaveDownloadClientInput, SaveRemotePathMappingInput,
};
use super::validation::{
    SQL_IN_CHUNK_SIZE, clean_opt, dedup_tag_ids, ensure_tags_exist, model_to_client_view,
    model_to_mapping_view, normalize_category, validate_client_url, validate_required_local_path,
    validate_required_name, validate_required_remote_path, validate_seed_relocate_path,
};
use super::{AcquisitionService, aad_download_client};

impl AcquisitionService {
    pub async fn list_download_clients(&self) -> Result<Vec<DownloadClientView>, CoreError> {
        let conn = self.db.read().conn();
        let rows = download_clients::Entity::find()
            .order_by_asc(download_clients::Column::Priority)
            .order_by_asc(download_clients::Column::Name)
            .all(conn)
            .await?;
        let mut tags_map: HashMap<i64, Vec<TagId>> = HashMap::new();
        if !rows.is_empty() {
            let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
            for chunk in ids.chunks(SQL_IN_CHUNK_SIZE) {
                for jt in download_client_tags::Entity::find()
                    .filter(download_client_tags::Column::DownloadClientId.is_in(chunk.iter().copied()))
                    .order_by_asc(download_client_tags::Column::TagId)
                    .all(conn)
                    .await?
                {
                    tags_map
                        .entry(jt.download_client_id)
                        .or_default()
                        .push(TagId::new(jt.tag_id));
                }
            }
        }
        let prowlarr = self.load_prowlarr_stored().await;
        Ok(rows
            .into_iter()
            .map(|r| {
                let tag_ids = tags_map.remove(&r.id).unwrap_or_default();
                let mut v = model_to_client_view(r, tag_ids);
                if prowlarr.synced_download_client_ids.contains(&v.id.as_i64()) {
                    v.source = "prowlarr".to_string();
                }
                v
            })
            .collect())
    }

    pub async fn get_download_client(
        &self,
        id: DownloadClientId,
    ) -> Result<DownloadClientView, CoreError> {
        let conn = self.db.read().conn();
        let row = download_clients::Entity::find_by_id(id.as_i64())
            .one(conn)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Download client {} not found", id.as_i64()))
            })?;
        let tag_ids = download_client_tags::Entity::find()
            .filter(download_client_tags::Column::DownloadClientId.eq(row.id))
            .order_by_asc(download_client_tags::Column::TagId)
            .all(conn)
            .await?
            .into_iter()
            .map(|jt| TagId::new(jt.tag_id))
            .collect();
        let prowlarr = self.load_prowlarr_stored().await;
        let mut v = model_to_client_view(row, tag_ids);
        if prowlarr.synced_download_client_ids.contains(&v.id.as_i64()) {
            v.source = "prowlarr".to_string();
        }
        Ok(v)
    }

    pub async fn create_download_client(
        &self,
        input: SaveDownloadClientInput,
    ) -> Result<DownloadClientView, CoreError> {
        let name = validate_required_name(&input.name, 128, "name")?;
        let base_url = validate_client_url(
            input.client_type,
            &input.base_url,
            self.data_dir.as_deref(),
        )?;
        let protocol = client_protocol(input.client_type);
        let raw_secret = input
            .secret
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let seed_relocate = validate_seed_relocate_path(
            input.client_type,
            input.seed_relocate_path.as_deref(),
            self.data_dir.as_deref(),
        )?;
        let dedup_tags = dedup_tag_ids(&input.tag_ids);
        let mut clean_options = input.options.clone();
        clean_options.normalize();
        let options_json = serde_json::to_string(&clean_options)
            .unwrap_or_else(|_| "{}".to_string());
        let now = Utc::now().fixed_offset();
        let secret_key = self.secret_key.clone();

        let saved = self
            .db
            .write_tx(|tx| {
                let name = name.clone();
                let base_url = base_url.clone();
                let username = clean_opt(input.username.clone(), 128);
                let raw_secret = raw_secret.clone();
                let cat_movies = normalize_category(input.category_movies.as_deref(), "movies");
                let cat_tv = normalize_category(input.category_tv.as_deref(), "tv");
                let cat_anime = normalize_category(input.category_anime.as_deref(), "anime");
                let seed_relocate = seed_relocate.clone();
                let options_json = options_json.clone();
                let dedup_tags = dedup_tags.clone();
                let secret_key = secret_key.clone();
                Box::pin(async move {
                    ensure_tags_exist(tx, &dedup_tags).await?;

                    let mut inserted = download_clients::ActiveModel {
                        name: Set(name),
                        client_type: Set(input.client_type.as_str().to_string()),
                        protocol: Set(protocol.as_str().to_string()),
                        base_url: Set(base_url),
                        username: Set(username),
                        secret_enc: Set(None),
                        category_movies: Set(cat_movies),
                        category_tv: Set(cat_tv),
                        category_anime: Set(cat_anime),
                        priority: Set(input.priority.max(1)),
                        enabled: Set(input.enabled),
                        remove_completed: Set(input.remove_completed),
                        remove_failed: Set(input.remove_failed),
                        add_paused: Set(input.add_paused),
                        ignore_tls_errors: Set(input.ignore_tls_errors),
                        seed_relocate_path: Set(seed_relocate),
                        options_json: Set(options_json),
                        last_error: Set(None),
                        last_checked_at: Set(None),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(
                                "A download client with that name already exists".into(),
                            )
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    if let Some(sec) = raw_secret {
                        let enc =
                            secret_key.encrypt_with_aad(&sec, &aad_download_client(inserted.id))?;
                        let mut active: download_clients::ActiveModel = inserted.into();
                        active.secret_enc = Set(Some(enc));
                        inserted = active.update(tx).await?;
                    }
                    insert_client_tags(tx, inserted.id, &dedup_tags).await?;
                    Ok::<_, CoreError>(inserted)
                })
            })
            .await?;

        Ok(model_to_client_view(saved, dedup_tags))
    }

    pub async fn update_download_client(
        &self,
        id: DownloadClientId,
        input: SaveDownloadClientInput,
    ) -> Result<DownloadClientView, CoreError> {
        let name = validate_required_name(&input.name, 128, "name")?;
        let base_url = validate_client_url(
            input.client_type,
            &input.base_url,
            self.data_dir.as_deref(),
        )?;
        let protocol = client_protocol(input.client_type);
        let new_secret_op: Option<Option<String>> = match input.secret.as_deref() {
            None => None,
            Some(raw) if raw.trim().is_empty() => Some(None),
            Some(raw) => Some(Some(
                self.secret_key
                    .encrypt_with_aad(raw.trim(), &aad_download_client(id.as_i64()))?,
            )),
        };
        let seed_relocate = validate_seed_relocate_path(
            input.client_type,
            input.seed_relocate_path.as_deref(),
            self.data_dir.as_deref(),
        )?;
        let dedup_tags = dedup_tag_ids(&input.tag_ids);
        let mut clean_options = input.options.clone();
        clean_options.normalize();
        let options_json = serde_json::to_string(&clean_options)
            .unwrap_or_else(|_| "{}".to_string());
        let now = Utc::now().fixed_offset();

        let saved = self
            .db
            .write_tx(|tx| {
                let name = name.clone();
                let base_url = base_url.clone();
                let username = clean_opt(input.username.clone(), 128);
                let new_secret_op = new_secret_op.clone();
                let cat_movies = normalize_category(input.category_movies.as_deref(), "movies");
                let cat_tv = normalize_category(input.category_tv.as_deref(), "tv");
                let cat_anime = normalize_category(input.category_anime.as_deref(), "anime");
                let seed_relocate = seed_relocate.clone();
                let options_json = options_json.clone();
                let dedup_tags = dedup_tags.clone();
                Box::pin(async move {
                    let Some(row) = download_clients::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Download client {} not found",
                            id.as_i64()
                        )));
                    };
                    if !client_capabilities(input.client_type).uses_local_filesystem
                        && new_secret_op.is_none()
                        && row.secret_enc.is_some()
                        && !same_url_origin(&row.base_url, &base_url)
                    {
                        return Err(CoreError::validation(
                            "Changing client base_url origin requires providing a new secret or clearing it explicitly",
                            Some("secret"),
                        ));
                    }
                    ensure_tags_exist(tx, &dedup_tags).await?;

                    let mut active: download_clients::ActiveModel = row.into();
                    active.name = Set(name);
                    active.client_type = Set(input.client_type.as_str().to_string());
                    active.protocol = Set(protocol.as_str().to_string());
                    active.base_url = Set(base_url);
                    active.username = Set(username);
                    if let Some(sec) = new_secret_op {
                        active.secret_enc = Set(sec);
                    }
                    active.category_movies = Set(cat_movies);
                    active.category_tv = Set(cat_tv);
                    active.category_anime = Set(cat_anime);
                    active.priority = Set(input.priority.max(1));
                    active.enabled = Set(input.enabled);
                    active.remove_completed = Set(input.remove_completed);
                    active.remove_failed = Set(input.remove_failed);
                    active.add_paused = Set(input.add_paused);
                    active.ignore_tls_errors = Set(input.ignore_tls_errors);
                    active.seed_relocate_path = Set(seed_relocate);
                    active.options_json = Set(options_json);
                    active.updated_at = Set(now);
                    let updated = active.update(tx).await.map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(
                                "A download client with that name already exists".into(),
                            )
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    download_client_tags::Entity::delete_many()
                        .filter(download_client_tags::Column::DownloadClientId.eq(updated.id))
                        .exec(tx)
                        .await?;
                    insert_client_tags(tx, updated.id, &dedup_tags).await?;
                    Ok::<_, CoreError>(updated)
                })
            })
            .await?;

        Ok(model_to_client_view(saved, dedup_tags))
    }

    pub async fn delete_download_client(&self, id: DownloadClientId) -> Result<(), CoreError> {
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    // Serialize against concurrent grabs on PostgreSQL so a grab cannot sneak in
                    // and commit with client_id = NULL after the active_count check.
                    if download_clients::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .is_none()
                    {
                        return Err(CoreError::NotFound(format!(
                            "Download client {} not found",
                            id.as_i64()
                        )));
                    }

                    let active_count = tracked_downloads::Entity::find()
                        .filter(tracked_downloads::Column::ClientId.eq(id.as_i64()))
                        .filter(
                            tracked_downloads::Column::State
                                .is_not_in(["imported", "failed", "removed"]),
                        )
                        .count(tx)
                        .await?;
                    if active_count > 0 {
                        return Err(CoreError::Conflict(format!(
                            "Cannot delete download client with {active_count} active download(s)"
                        )));
                    }

                    let res = download_clients::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await
                        .map_err(|e| {
                            if is_foreign_key_violation(&e) {
                                CoreError::Conflict(
                                    "Cannot delete download client referenced by active records"
                                        .into(),
                                )
                            } else {
                                CoreError::from(e)
                            }
                        })?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Download client {} not found",
                            id.as_i64()
                        )));
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await
    }

    pub async fn test_download_client(
        &self,
        id: DownloadClientId,
    ) -> Result<ClientTestResult, CoreError> {
        let row = download_clients::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Download client {} not found", id.as_i64()))
            })?;
        let parsed_type = row.client_type.parse::<DownloadClientType>()?;
        if client_capabilities(parsed_type).test_writes_to_disk
            && crate::media_fs::load_media_management_config(&self.config_store)
                .await?
                .read_only_mode
        {
            return Err(CoreError::Forbidden(
                "Read-Only Safe Mode is enabled; Blackhole write probe tests are blocked"
                    .to_string(),
            ));
        }
        let client = self.build_client_adapter(&row)?;
        let res = client.test().await;
        let now = Utc::now().fixed_offset();

        let (result, last_err) = match res {
            Ok(mut test_res) => {
                test_res.message = redact_urls_in_text(&test_res.message);
                let err = (!test_res.ok).then(|| test_res.message.clone());
                (test_res, err)
            }
            Err(err) => {
                let msg = redact_urls_in_text(&err.to_string());
                let ctype = row
                    .client_type
                    .parse::<DownloadClientType>()
                    .unwrap_or(DownloadClientType::Qbittorrent);
                (
                    ClientTestResult {
                        ok: false,
                        client_type: ctype,
                        version: None,
                        message: msg.clone(),
                    },
                    Some(msg),
                )
            }
        };

        if let Err(err) = self
            .db
            .write_tx(|tx| {
                let last_err = last_err.clone();
                Box::pin(async move {
                    if let Some(existing) = download_clients::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    {
                        let mut active: download_clients::ActiveModel = existing.into();
                        active.last_error = Set(last_err);
                        active.last_checked_at = Set(Some(now));
                        active.update(tx).await?;
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await
        {
            tracing::warn!(
                client_id = id.as_i64(),
                error = %err,
                "Failed to persist download client test outcome"
            );
        }

        Ok(result)
    }

    /// Test an unsaved (or currently-being-edited) download client connection before saving.
    pub async fn test_download_client_config(
        &self,
        existing_id: Option<DownloadClientId>,
        client_type: DownloadClientType,
        base_url: &str,
        username: Option<String>,
        secret: Option<String>,
        ignore_tls_errors: bool,
    ) -> Result<ClientTestResult, CoreError> {
        let caps = client_capabilities(client_type);
        if caps.test_writes_to_disk
            && crate::media_fs::load_media_management_config(&self.config_store)
                .await?
                .read_only_mode
        {
            return Err(CoreError::Forbidden(
                "Read-Only Safe Mode is enabled; Blackhole write probe tests are blocked"
                    .to_string(),
            ));
        }
        let clean_url = validate_client_url(client_type, base_url, self.data_dir.as_deref())?;
        let resolved_secret = match secret.filter(|s| !s.trim().is_empty()) {
            Some(s) => Some(s.trim().to_string()),
            None => match existing_id {
                Some(id) => {
                    if let Some(row) = download_clients::Entity::find_by_id(id.as_i64())
                        .one(self.db.read().conn())
                        .await?
                    {
                        match row.secret_enc.as_deref() {
                            Some(enc) => {
                                if !caps.uses_local_filesystem
                                    && !same_url_origin(&row.base_url, &clean_url)
                                {
                                    return Err(CoreError::validation(
                                        "Testing client against a different base_url origin requires providing a new secret",
                                        Some("secret"),
                                    ));
                                }
                                Some(
                                    self.secret_key
                                        .decrypt_with_aad(enc, &aad_download_client(row.id))?
                                        .expose_secret()
                                        .to_string(),
                                )
                            }
                            None => None,
                        }
                    } else {
                        None
                    }
                }
                None => None,
            },
        };
        let conn = ClientConnection {
            client_type,
            base_url: clean_url,
            username: clean_opt(username, 128),
            secret: resolved_secret,
            ignore_tls_errors,
            completed_path: None,
        };
        let client = build_download_client(
            self.http_factory.clone(),
            "test".to_string(),
            client_type.as_str().to_string(),
            conn,
        );
        match client.test().await {
            Ok(mut test_res) => {
                test_res.message = redact_urls_in_text(&test_res.message);
                Ok(test_res)
            }
            Err(err) => Ok(ClientTestResult {
                ok: false,
                client_type,
                version: None,
                message: redact_urls_in_text(&err.to_string()),
            }),
        }
    }

    pub async fn list_remote_path_mappings(&self) -> Result<Vec<RemotePathMappingView>, CoreError> {
        let rows = remote_path_mappings::Entity::find()
            .order_by_asc(remote_path_mappings::Column::Host)
            .order_by_asc(remote_path_mappings::Column::Id)
            .all(self.db.read().conn())
            .await?;
        Ok(rows.into_iter().map(model_to_mapping_view).collect())
    }

    pub async fn create_remote_path_mapping(
        &self,
        input: SaveRemotePathMappingInput,
    ) -> Result<RemotePathMappingView, CoreError> {
        let host = validate_required_name(&input.host, 255, "host")?;
        let remote_path = validate_required_remote_path(&input.remote_path, "remote_path")?;
        let local_path = validate_required_local_path(
            &input.local_path,
            "local_path",
            self.data_dir.as_deref(),
        )?;
        let now = Utc::now().fixed_offset();

        let saved = self
            .db
            .write_tx(|tx| {
                let host = host.clone();
                let remote_path = remote_path.clone();
                let local_path = local_path.clone();
                Box::pin(async move {
                    remote_path_mappings::ActiveModel {
                        host: Set(host),
                        remote_path: Set(remote_path),
                        local_path: Set(local_path),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(CoreError::from)
                })
            })
            .await?;

        Ok(model_to_mapping_view(saved))
    }

    pub async fn update_remote_path_mapping(
        &self,
        id: RemotePathMappingId,
        input: SaveRemotePathMappingInput,
    ) -> Result<RemotePathMappingView, CoreError> {
        let host = validate_required_name(&input.host, 255, "host")?;
        let remote_path = validate_required_remote_path(&input.remote_path, "remote_path")?;
        let local_path = validate_required_local_path(
            &input.local_path,
            "local_path",
            self.data_dir.as_deref(),
        )?;
        let now = Utc::now().fixed_offset();

        let saved = self
            .db
            .write_tx(|tx| {
                let host = host.clone();
                let remote_path = remote_path.clone();
                let local_path = local_path.clone();
                Box::pin(async move {
                    let Some(row) = remote_path_mappings::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Remote path mapping {} not found",
                            id.as_i64()
                        )));
                    };
                    let mut active: remote_path_mappings::ActiveModel = row.into();
                    active.host = Set(host);
                    active.remote_path = Set(remote_path);
                    active.local_path = Set(local_path);
                    active.updated_at = Set(now);
                    active.update(tx).await.map_err(CoreError::from)
                })
            })
            .await?;

        Ok(model_to_mapping_view(saved))
    }

    pub async fn delete_remote_path_mapping(
        &self,
        id: RemotePathMappingId,
    ) -> Result<(), CoreError> {
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let res = remote_path_mappings::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Remote path mapping {} not found",
                            id.as_i64()
                        )));
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await
    }

    pub(crate) fn build_client_adapter(
        &self,
        row: &download_clients::Model,
    ) -> Result<Box<dyn DownloadClient>, CoreError> {
        let ctype = row.client_type.parse::<DownloadClientType>()?;
        let secret = match row.secret_enc.as_deref() {
            Some(enc) => Some(
                self.secret_key
                    .decrypt_with_aad(enc, &aad_download_client(row.id))?
                    .expose_secret()
                    .to_string(),
            ),
            None => None,
        };
        let conn = ClientConnection {
            client_type: ctype,
            base_url: row.base_url.clone(),
            username: row.username.clone(),
            secret,
            ignore_tls_errors: row.ignore_tls_errors,
            completed_path: row.seed_relocate_path.clone(),
        };
        Ok(build_download_client(
            self.http_factory.clone(),
            row.id.to_string(),
            row.name.clone(),
            conn,
        ))
    }

    pub(crate) async fn load_remote_path_rules(
        &self,
    ) -> Result<Vec<RemotePathMappingRule>, CoreError> {
        let rows = remote_path_mappings::Entity::find()
            .order_by_asc(remote_path_mappings::Column::Id)
            .all(self.db.read().conn())
            .await?;
        Ok(rows
            .into_iter()
            .map(|r| RemotePathMappingRule {
                host: r.host,
                remote_path: r.remote_path,
                local_path: r.local_path,
            })
            .collect())
    }
}

async fn insert_client_tags(
    tx: &sea_orm::DatabaseTransaction,
    client_id: i64,
    tag_ids: &[TagId],
) -> Result<(), CoreError> {
    if tag_ids.is_empty() {
        return Ok(());
    }
    for chunk in tag_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let models: Vec<download_client_tags::ActiveModel> = chunk
            .iter()
            .map(|tid| download_client_tags::ActiveModel {
                download_client_id: Set(client_id),
                tag_id: Set(tid.as_i64()),
            })
            .collect();
        download_client_tags::Entity::insert_many(models)
            .exec(tx)
            .await?;
    }
    Ok(())
}
