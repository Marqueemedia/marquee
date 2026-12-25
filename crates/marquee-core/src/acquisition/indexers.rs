//! Indexer CRUD, encrypted credential/URL storage, connection testing, and capability caching.
//!
//! Owns `indexers` and `indexer_tags` management, telemetry updates, and `HttpIndexerClient`
//! construction on `AcquisitionService`. Does *not* own Prowlarr sync (`acquisition::prowlarr`)
//! or release querying/ranking (`acquisition::search`).
//! Invariants: encrypts API keys, `TorrentRss` URLs, and `additional_params` with per-row AAD; rejects `enc:` prefix spoofing.

use std::collections::HashMap;
use std::time::Instant;

use chrono::{Duration, Utc};
use marquee_db::entities::{download_clients, indexer_tags, indexers};
use marquee_domain::{DownloadClientId, IndexerId, IndexerProtocol, TagId};
use marquee_integrations::http::{
    configured_env_proxy_url, redact_additional_params, redact_url_secrets, redact_urls_in_text,
    same_url_origin,
};
use marquee_integrations::indexers::{
    HttpIndexerClient, IndexerCapabilities, IndexerClient, IndexerConfig,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use secrecy::{ExposeSecret, SecretString};

use crate::crypto::SecretKey;
use crate::error::{CoreError, is_unique_violation};

use super::types::{IndexerView, SaveIndexerInput};
use super::validation::{
    SQL_IN_CHUNK_SIZE, classify_indexer_error, dedup_tag_ids, ensure_tags_exist,
    is_prowlarr_indexer, model_to_indexer_view, normalize_seed_ratio_limit,
    normalized_prowlarr_prefix, redact_display_url, validate_additional_params, validate_api_path,
    validate_indexer_url, validate_required_name,
};
use super::{
    AcquisitionService, aad_indexer, aad_indexer_additional_params, aad_indexer_base_url,
};

const ENC_PREFIX: &str = "enc:";

fn encrypt_prefixed(secret_key: &SecretKey, plaintext: &str, aad: &[u8]) -> Result<String, CoreError> {
    Ok(format!("{ENC_PREFIX}{}", secret_key.encrypt_with_aad(plaintext, aad)?))
}

fn decrypt_prefixed(secret_key: &SecretKey, stored: &str, aad: &[u8]) -> Result<String, CoreError> {
    if let Some(ciphertext) = stored.strip_prefix(ENC_PREFIX) {
        Ok(secret_key
            .decrypt_with_aad(ciphertext, aad)?
            .expose_secret()
            .to_string())
    } else {
        Ok(stored.to_string())
    }
}

fn decrypt_optional_prefixed(
    secret_key: &SecretKey,
    stored: Option<&str>,
    aad: &[u8],
) -> Result<Option<String>, CoreError> {
    stored.map(|s| decrypt_prefixed(secret_key, s, aad)).transpose()
}

impl AcquisitionService {
    fn indexer_model_to_view(&self, r: indexers::Model, tag_ids: Vec<TagId>) -> IndexerView {
        let dec_base_url = match decrypt_prefixed(&self.secret_key, &r.base_url, &aad_indexer_base_url(r.id)) {
            Ok(url) => url,
            Err(err) => {
                tracing::warn!(
                    indexer_id = r.id,
                    error = %err,
                    "Failed to decrypt indexer base_url when building view"
                );
                String::new()
            }
        };
        let dec_additional = match decrypt_optional_prefixed(
            &self.secret_key,
            r.additional_params.as_deref(),
            &aad_indexer_additional_params(r.id),
        ) {
            Ok(params) => params,
            Err(err) => {
                tracing::warn!(
                    indexer_id = r.id,
                    error = %err,
                    "Failed to decrypt indexer additional_params when building view"
                );
                None
            }
        };
        model_to_indexer_view(r, dec_base_url, dec_additional, tag_ids)
    }

    pub async fn list_indexers(&self) -> Result<Vec<IndexerView>, CoreError> {
        let conn = self.db.read().conn();
        let rows = indexers::Entity::find()
            .order_by_asc(indexers::Column::Priority)
            .order_by_asc(indexers::Column::Name)
            .all(conn)
            .await?;
        let mut tags_map: HashMap<i64, Vec<TagId>> = HashMap::new();
        if !rows.is_empty() {
            let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
            for chunk in ids.chunks(SQL_IN_CHUNK_SIZE) {
                for jt in indexer_tags::Entity::find()
                    .filter(indexer_tags::Column::IndexerId.is_in(chunk.iter().copied()))
                    .order_by_asc(indexer_tags::Column::TagId)
                    .all(conn)
                    .await?
                {
                    tags_map
                        .entry(jt.indexer_id)
                        .or_default()
                        .push(TagId::new(jt.tag_id));
                }
            }
        }
        let prowlarr = self.load_prowlarr_stored().await;
        let prowlarr_prefix = normalized_prowlarr_prefix(&prowlarr.base_url);
        Ok(rows
            .into_iter()
            .map(|r| {
                let tag_ids = tags_map.remove(&r.id).unwrap_or_default();
                let mut v = self.indexer_model_to_view(r, tag_ids);
                if is_prowlarr_indexer(&v, &prowlarr.synced_indexer_ids, &prowlarr_prefix) {
                    v.source = "prowlarr".to_string();
                }
                v
            })
            .collect())
    }

    pub async fn get_indexer(&self, id: IndexerId) -> Result<IndexerView, CoreError> {
        let conn = self.db.read().conn();
        let row = indexers::Entity::find_by_id(id.as_i64())
            .one(conn)
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Indexer {} not found", id.as_i64())))?;
        let tag_ids = indexer_tags::Entity::find()
            .filter(indexer_tags::Column::IndexerId.eq(row.id))
            .order_by_asc(indexer_tags::Column::TagId)
            .all(conn)
            .await?
            .into_iter()
            .map(|jt| TagId::new(jt.tag_id))
            .collect();
        let prowlarr = self.load_prowlarr_stored().await;
        let prowlarr_prefix = normalized_prowlarr_prefix(&prowlarr.base_url);
        let mut v = self.indexer_model_to_view(row, tag_ids);
        if is_prowlarr_indexer(&v, &prowlarr.synced_indexer_ids, &prowlarr_prefix) {
            v.source = "prowlarr".to_string();
        }
        Ok(v)
    }

    pub async fn create_indexer(&self, input: SaveIndexerInput) -> Result<IndexerView, CoreError> {
        let name = validate_required_name(&input.name, 128, "name")?;
        let base_url = validate_indexer_url(input.protocol, &input.base_url)?;
        let raw_key = input
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let cats_json = serde_json::to_string(&input.categories).unwrap_or_else(|_| "[]".into());
        let api_path = validate_api_path(input.api_path.as_deref())?;
        let additional_params = validate_additional_params(input.additional_params.as_deref())?;
        if additional_params
            .as_deref()
            .is_some_and(|s| s.starts_with(ENC_PREFIX))
        {
            return Err(CoreError::validation(
                "additional_params must not start with reserved prefix 'enc:'",
                Some("additional_params"),
            ));
        }
        let seed_ratio_limit = normalize_seed_ratio_limit(input.seed_ratio_limit);
        let dedup_tags = dedup_tag_ids(&input.tag_ids);
        let now = Utc::now().fixed_offset();
        let secret_key = self.secret_key.clone();

        let saved = self
            .db
            .write_tx(|tx| {
                let name = name.clone();
                let base_url = base_url.clone();
                let raw_key = raw_key.clone();
                let cats_json = cats_json.clone();
                let api_path = api_path.clone();
                let additional_params = additional_params.clone();
                let dedup_tags = dedup_tags.clone();
                let secret_key = secret_key.clone();
                Box::pin(async move {
                    if let Some(dc_id) = input.download_client_id
                        && download_clients::Entity::find_by_id(dc_id.as_i64())
                            .one(tx)
                            .await?
                            .is_none()
                    {
                        return Err(CoreError::validation(
                            "Referenced download_client_id does not exist",
                            Some("download_client_id"),
                        ));
                    }
                    ensure_tags_exist(tx, &dedup_tags).await?;

                    let initial_base_url = if input.protocol == IndexerProtocol::TorrentRss {
                        String::new()
                    } else {
                        base_url.clone()
                    };

                    let mut inserted = indexers::ActiveModel {
                        name: Set(name),
                        protocol: Set(input.protocol.as_str().to_string()),
                        base_url: Set(initial_base_url),
                        api_key_enc: Set(None),
                        categories_json: Set(cats_json),
                        enabled: Set(input.enabled),
                        enable_rss: Set(input.enable_rss),
                        enable_interactive_search: Set(input.enable_interactive_search),
                        enable_automatic_search: Set(input.enable_automatic_search),
                        priority: Set(input.priority.max(1)),
                        rate_limit_per_min: Set(input.rate_limit_per_min.max(1)),
                        minimum_seeders: Set(input.minimum_seeders.max(0)),
                        use_proxy: Set(input.use_proxy),
                        download_client_id: Set(input.download_client_id.map(DownloadClientId::as_i64)),
                        api_path: Set(api_path),
                        additional_params: Set(None),
                        retention_days: Set(input.retention_days.filter(|&d| d >= 0)),
                        allow_insecure_tls: Set(input.allow_insecure_tls),
                        total_queries: Set(0),
                        total_failures: Set(0),
                        consecutive_failures: Set(0),
                        avg_response_ms: Set(0),
                        last_error: Set(None),
                        backoff_until: Set(None),
                        last_checked_at: Set(None),
                        seed_ratio_limit: Set(seed_ratio_limit),
                        seed_time_limit_mins: Set(input.seed_time_limit_mins.filter(|&m| m >= 0)),
                        season_pack_seed_time_mins: Set(
                            input.season_pack_seed_time_mins.filter(|&m| m >= 0)
                        ),
                        freeleech_mode: Set(input.freeleech_mode.as_str().to_string()),
                        skip_stalled_strikes: Set(input.skip_stalled_strikes),
                        last_rss_guid: Set(None),
                        last_rss_pub_date: Set(None),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict("An indexer with that name already exists".into())
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    let needs_enc_update = raw_key.is_some()
                        || input.protocol == IndexerProtocol::TorrentRss
                        || additional_params.is_some();
                    if needs_enc_update {
                        let row_id = inserted.id;
                        let mut active: indexers::ActiveModel = inserted.into();
                        if let Some(key) = raw_key {
                            let enc = secret_key.encrypt_with_aad(&key, &aad_indexer(row_id))?;
                            active.api_key_enc = Set(Some(enc));
                        }
                        if input.protocol == IndexerProtocol::TorrentRss {
                            let enc_url = encrypt_prefixed(
                                &secret_key,
                                &base_url,
                                &aad_indexer_base_url(row_id),
                            )?;
                            active.base_url = Set(enc_url);
                        }
                        if let Some(params) = additional_params {
                            let enc_params = encrypt_prefixed(
                                &secret_key,
                                &params,
                                &aad_indexer_additional_params(row_id),
                            )?;
                            active.additional_params = Set(Some(enc_params));
                        }
                        inserted = active.update(tx).await?;
                    }
                    insert_indexer_tags(tx, inserted.id, &dedup_tags).await?;
                    Ok::<_, CoreError>(inserted)
                })
            })
            .await?;

        Ok(self.indexer_model_to_view(saved, dedup_tags))
    }

    pub async fn update_indexer(
        &self,
        id: IndexerId,
        input: SaveIndexerInput,
    ) -> Result<IndexerView, CoreError> {
        let name = validate_required_name(&input.name, 128, "name")?;
        let base_url = validate_indexer_url(input.protocol, &input.base_url)?;
        let new_key_op: Option<Option<String>> = match input.api_key.as_deref() {
            None => None,
            Some(raw) if raw.trim().is_empty() => Some(None),
            Some(raw) => Some(Some(
                self.secret_key
                    .encrypt_with_aad(raw.trim(), &aad_indexer(id.as_i64()))?,
            )),
        };
        let cats_json = serde_json::to_string(&input.categories).unwrap_or_else(|_| "[]".into());
        let api_path = validate_api_path(input.api_path.as_deref())?;
        let submitted_raw_additional = input
            .additional_params
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let submitted_is_enc = submitted_raw_additional
            .as_deref()
            .is_some_and(|s| s.starts_with(ENC_PREFIX));
        let validated_additional_params = if submitted_is_enc {
            None
        } else {
            validate_additional_params(submitted_raw_additional.as_deref())?
        };
        let seed_ratio_limit = normalize_seed_ratio_limit(input.seed_ratio_limit);
        let dedup_tags = dedup_tag_ids(&input.tag_ids);
        let now = Utc::now().fixed_offset();
        let secret_key = self.secret_key.clone();

        let saved = self
            .db
            .write_tx(|tx| {
                let name = name.clone();
                let base_url = base_url.clone();
                let new_key_op = new_key_op.clone();
                let cats_json = cats_json.clone();
                let api_path = api_path.clone();
                let submitted_raw_additional = submitted_raw_additional.clone();
                let validated_additional_params = validated_additional_params.clone();
                let dedup_tags = dedup_tags.clone();
                let secret_key = secret_key.clone();
                Box::pin(async move {
                    let Some(row) = indexers::Entity::find_by_id(id.as_i64()).one(tx).await? else {
                        return Err(CoreError::NotFound(format!(
                            "Indexer {} not found",
                            id.as_i64()
                        )));
                    };
                    let existing_base_url = decrypt_prefixed(
                        &secret_key,
                        &row.base_url,
                        &aad_indexer_base_url(row.id),
                    )?;
                    let existing_additional_params = decrypt_optional_prefixed(
                        &secret_key,
                        row.additional_params.as_deref(),
                        &aad_indexer_additional_params(row.id),
                    )?;

                    let origin_matches = same_url_origin(&existing_base_url, &base_url);
                    let effective_base_url = if origin_matches
                        && (base_url == redact_url_secrets(&existing_base_url)
                            || base_url == redact_display_url(&existing_base_url))
                    {
                        existing_base_url.clone()
                    } else {
                        base_url.clone()
                    };

                    if new_key_op.is_none()
                        && row.api_key_enc.is_some()
                        && !same_url_origin(&existing_base_url, &effective_base_url)
                    {
                        return Err(CoreError::validation(
                            "Changing indexer base_url origin requires providing a new api_key or clearing it explicitly",
                            Some("api_key"),
                        ));
                    }
                    if let Some(dc_id) = input.download_client_id
                        && download_clients::Entity::find_by_id(dc_id.as_i64())
                            .one(tx)
                            .await?
                            .is_none()
                    {
                        return Err(CoreError::validation(
                            "Referenced download_client_id does not exist",
                            Some("download_client_id"),
                        ));
                    }
                    ensure_tags_exist(tx, &dedup_tags).await?;

                    let effective_additional_plain = if submitted_is_enc {
                        if submitted_raw_additional != row.additional_params {
                            return Err(CoreError::validation(
                                "additional_params must not start with reserved prefix 'enc:'",
                                Some("additional_params"),
                            ));
                        }
                        if !same_url_origin(&existing_base_url, &effective_base_url) {
                            return Err(CoreError::validation(
                                "Changing indexer base_url origin requires re-entering or clearing additional_params",
                                Some("additional_params"),
                            ));
                        }
                        existing_additional_params.clone()
                    } else {
                        match (&validated_additional_params, &existing_additional_params) {
                            (Some(submitted), Some(existing_plain))
                                if redact_additional_params(existing_plain) == *submitted =>
                            {
                                if !same_url_origin(&existing_base_url, &effective_base_url) {
                                    return Err(CoreError::validation(
                                        "Changing indexer base_url origin requires re-entering or clearing additional_params",
                                        Some("additional_params"),
                                    ));
                                }
                                Some(existing_plain.clone())
                            }
                            _ => validated_additional_params.clone(),
                        }
                    };

                    let stored_base_url = if input.protocol == IndexerProtocol::TorrentRss {
                        encrypt_prefixed(
                            &secret_key,
                            &effective_base_url,
                            &aad_indexer_base_url(row.id),
                        )?
                    } else {
                        effective_base_url
                    };
                    let stored_additional_params = effective_additional_plain
                        .as_deref()
                        .map(|p| {
                            encrypt_prefixed(
                                &secret_key,
                                p,
                                &aad_indexer_additional_params(row.id),
                            )
                        })
                        .transpose()?;

                    let mut active: indexers::ActiveModel = row.into();
                    active.name = Set(name);
                    active.protocol = Set(input.protocol.as_str().to_string());
                    active.base_url = Set(stored_base_url);
                    if let Some(key_opt) = new_key_op {
                        active.api_key_enc = Set(key_opt);
                    }
                    active.categories_json = Set(cats_json);
                    active.enabled = Set(input.enabled);
                    active.enable_rss = Set(input.enable_rss);
                    active.enable_interactive_search = Set(input.enable_interactive_search);
                    active.enable_automatic_search = Set(input.enable_automatic_search);
                    active.priority = Set(input.priority.max(1));
                    active.rate_limit_per_min = Set(input.rate_limit_per_min.max(1));
                    active.minimum_seeders = Set(input.minimum_seeders.max(0));
                    active.use_proxy = Set(input.use_proxy);
                    active.download_client_id =
                        Set(input.download_client_id.map(DownloadClientId::as_i64));
                    active.api_path = Set(api_path);
                    active.additional_params = Set(stored_additional_params);
                    active.retention_days = Set(input.retention_days.filter(|&d| d >= 0));
                    active.allow_insecure_tls = Set(input.allow_insecure_tls);
                    active.seed_ratio_limit = Set(seed_ratio_limit);
                    active.seed_time_limit_mins =
                        Set(input.seed_time_limit_mins.filter(|&m| m >= 0));
                    active.season_pack_seed_time_mins =
                        Set(input.season_pack_seed_time_mins.filter(|&m| m >= 0));
                    active.freeleech_mode = Set(input.freeleech_mode.as_str().to_string());
                    active.skip_stalled_strikes = Set(input.skip_stalled_strikes);
                    active.updated_at = Set(now);
                    let updated = active.update(tx).await.map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict("An indexer with that name already exists".into())
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    indexer_tags::Entity::delete_many()
                        .filter(indexer_tags::Column::IndexerId.eq(updated.id))
                        .exec(tx)
                        .await?;
                    insert_indexer_tags(tx, updated.id, &dedup_tags).await?;
                    Ok::<_, CoreError>(updated)
                })
            })
            .await?;

        self.indexer_caps_cache.invalidate(&saved.id).await;
        Ok(self.indexer_model_to_view(saved, dedup_tags))
    }

    pub async fn delete_indexer(&self, id: IndexerId) -> Result<(), CoreError> {
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let res = indexers::Entity::delete_by_id(id.as_i64()).exec(tx).await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Indexer {} not found",
                            id.as_i64()
                        )));
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await?;
        self.indexer_caps_cache.invalidate(&id.as_i64()).await;
        Ok(())
    }

    pub async fn test_indexer(&self, id: IndexerId) -> Result<IndexerCapabilities, CoreError> {
        let row = indexers::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Indexer {} not found", id.as_i64())))?;
        let client = self.build_indexer_adapter(&row)?;
        let started = Instant::now();
        let res = client.capabilities().await;
        let latency_ms = i32::try_from(started.elapsed().as_millis()).unwrap_or(i32::MAX);

        match res {
            Ok(caps) => {
                self.indexer_caps_cache
                    .insert(row.id, Some(caps.clone()))
                    .await;
                self.record_indexer_outcome(row.id, true, latency_ms, None, None, false)
                    .await;
                Ok(caps)
            }
            Err(err) => {
                let redacted = redact_urls_in_text(&err.to_string());
                let (retry_after, is_local) = classify_indexer_error(&err);
                self.record_indexer_outcome(
                    row.id,
                    false,
                    latency_ms,
                    Some(redacted.clone()),
                    retry_after,
                    is_local,
                )
                .await;
                Err(CoreError::BadRequest(format!(
                    "Indexer capability test failed: {redacted}"
                )))
            }
        }
    }

    /// Test an unsaved (or currently-being-edited) indexer connection and return its capabilities.
    #[allow(clippy::too_many_arguments)]
    pub async fn test_indexer_config(
        &self,
        existing_id: Option<IndexerId>,
        protocol: IndexerProtocol,
        base_url: &str,
        api_path: Option<String>,
        api_key: Option<String>,
        allow_insecure_tls: bool,
        additional_params: Option<String>,
        use_proxy: Option<bool>,
    ) -> Result<IndexerCapabilities, CoreError> {
        let clean_url = validate_indexer_url(protocol, base_url)?;
        let clean_api_path = validate_api_path(api_path.as_deref())?;
        let clean_additional_params = validate_additional_params(additional_params.as_deref())?;
        let existing_row = if let Some(id) = existing_id {
            indexers::Entity::find_by_id(id.as_i64())
                .one(self.db.read().conn())
                .await?
        } else {
            None
        };

        let existing_decrypted = if let Some(ref row) = existing_row {
            let dec_url = decrypt_prefixed(
                &self.secret_key,
                &row.base_url,
                &aad_indexer_base_url(row.id),
            )?;
            let dec_params = decrypt_optional_prefixed(
                &self.secret_key,
                row.additional_params.as_deref(),
                &aad_indexer_additional_params(row.id),
            )?;
            Some((dec_url, dec_params))
        } else {
            None
        };

        let effective_url = match existing_decrypted.as_ref() {
            Some((existing_url, _))
                if same_url_origin(existing_url, &clean_url)
                    && (clean_url == redact_url_secrets(existing_url)
                        || clean_url == redact_display_url(existing_url)) =>
            {
                existing_url.clone()
            }
            _ => clean_url,
        };

        let effective_additional_params = match (
            clean_additional_params.as_deref(),
            existing_decrypted.as_ref(),
        ) {
            (Some(submitted), Some((existing_url, Some(existing_params))))
                if redact_additional_params(existing_params) == submitted =>
            {
                if !same_url_origin(existing_url, &effective_url) {
                    return Err(CoreError::validation(
                        "Testing indexer against a different base_url origin requires re-entering additional_params",
                        Some("additional_params"),
                    ));
                }
                Some(existing_params.clone())
            }
            _ => clean_additional_params,
        };

        let resolved_key = match api_key.filter(|k| !k.trim().is_empty()) {
            Some(k) => Some(SecretString::new(k.trim().to_string().into())),
            None => match (existing_row.as_ref(), existing_decrypted.as_ref()) {
                (Some(row), Some((existing_url, _))) => match row.api_key_enc.as_deref() {
                    Some(enc) => {
                        if !same_url_origin(existing_url, &effective_url) {
                            return Err(CoreError::validation(
                                "Testing indexer against a different base_url origin requires providing a new api_key",
                                Some("api_key"),
                            ));
                        }
                        Some(
                            self.secret_key
                                .decrypt_with_aad(enc, &aad_indexer(row.id))?,
                        )
                    }
                    None => None,
                },
                _ => None,
            },
        };

        let effective_use_proxy =
            use_proxy.unwrap_or_else(|| existing_row.as_ref().is_some_and(|r| r.use_proxy));
        let proxy_url = if effective_use_proxy {
            let Some(url) = configured_env_proxy_url() else {
                return Err(CoreError::validation(
                    "Indexer requires proxy (use_proxy = true) but no outbound proxy URL is configured",
                    Some("use_proxy"),
                ));
            };
            Some(url)
        } else {
            None
        };

        let cfg = IndexerConfig {
            id: "test".to_string(),
            name: "test".to_string(),
            protocol,
            base_url: effective_url,
            api_path: Some(clean_api_path),
            api_key: resolved_key,
            categories: Vec::new(),
            rate_limit_per_min: Some(60),
            additional_params: effective_additional_params,
            retention_days: None,
            allow_insecure_tls,
            proxy_url,
        };
        let client = HttpIndexerClient::new(
            self.http_factory.clone(),
            self.http_resilience.clone(),
            cfg,
        );
        let caps = client.capabilities().await.map_err(|err| {
            let redacted = redact_urls_in_text(&err.to_string());
            CoreError::BadRequest(format!("Indexer capability test failed: {redacted}"))
        })?;
        if let Some(eid) = existing_id {
            self.indexer_caps_cache
                .insert(eid.as_i64(), Some(caps.clone()))
                .await;
        }
        Ok(caps)
    }

    /// Lazily resolves cached `<caps>` for an indexer with negative caching (`None`),
    /// avoiding repeated `t=caps` requests after restarts without tripping error backoff.
    pub(super) async fn resolve_indexer_caps(
        &self,
        idx_row: &indexers::Model,
        client: &HttpIndexerClient,
    ) -> Option<IndexerCapabilities> {
        if let Some(cached) = self.indexer_caps_cache.get(&idx_row.id).await {
            return cached;
        }
        if idx_row.protocol.eq_ignore_ascii_case("torrent_rss") {
            self.indexer_caps_cache.insert(idx_row.id, None).await;
            return None;
        }
        let fetched = tokio::time::timeout(
            std::time::Duration::from_secs(4),
            client.capabilities(),
        )
        .await;
        match fetched {
            Ok(Ok(caps)) => {
                self.indexer_caps_cache
                    .insert(idx_row.id, Some(caps.clone()))
                    .await;
                Some(caps)
            }
            _ => {
                self.indexer_caps_cache.insert(idx_row.id, None).await;
                None
            }
        }
    }

    pub async fn reset_indexer_health(&self, id: IndexerId) -> Result<IndexerView, CoreError> {
        let now = Utc::now().fixed_offset();
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let Some(existing) = indexers::Entity::find_by_id(id.as_i64()).one(tx).await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Indexer {} not found",
                            id.as_i64()
                        )));
                    };
                    let mut active: indexers::ActiveModel = existing.into();
                    active.consecutive_failures = Set(0);
                    active.last_error = Set(None);
                    active.backoff_until = Set(None);
                    active.updated_at = Set(now);
                    active.update(tx).await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await?;
        self.get_indexer(id).await
    }

    pub(crate) fn build_indexer_adapter(
        &self,
        row: &indexers::Model,
    ) -> Result<HttpIndexerClient, CoreError> {
        let proxy_url = if row.use_proxy {
            let Some(url) = configured_env_proxy_url() else {
                return Err(CoreError::validation(
                    format!(
                        "Indexer '{}' requires proxy (use_proxy = true) but no outbound proxy URL is configured",
                        row.name
                    ),
                    Some("use_proxy"),
                ));
            };
            Some(url)
        } else {
            None
        };
        let protocol = row.protocol.parse::<IndexerProtocol>()?;
        let api_key = match row.api_key_enc.as_deref() {
            Some(enc) => Some(
                self.secret_key
                    .decrypt_with_aad(enc, &aad_indexer(row.id))?,
            ),
            None => None,
        };
        let decrypted_base_url = decrypt_prefixed(
            &self.secret_key,
            &row.base_url,
            &aad_indexer_base_url(row.id),
        )?;
        let decrypted_additional_params = decrypt_optional_prefixed(
            &self.secret_key,
            row.additional_params.as_deref(),
            &aad_indexer_additional_params(row.id),
        )?;
        let categories: Vec<i32> = serde_json::from_str(&row.categories_json).unwrap_or_default();
        let cfg = IndexerConfig {
            id: row.id.to_string(),
            name: row.name.clone(),
            protocol,
            base_url: decrypted_base_url,
            api_path: Some(row.api_path.clone()),
            api_key,
            categories,
            rate_limit_per_min: u32::try_from(row.rate_limit_per_min.max(1)).ok(),
            additional_params: decrypted_additional_params,
            retention_days: row.retention_days,
            allow_insecure_tls: row.allow_insecure_tls,
            proxy_url,
        };
        Ok(HttpIndexerClient::new(
            self.http_factory.clone(),
            self.http_resilience.clone(),
            cfg,
        ))
    }

    pub(crate) async fn record_indexer_outcome(
        &self,
        indexer_id: i64,
        ok: bool,
        latency_ms: i32,
        err: Option<String>,
        retry_after_secs: Option<u64>,
        is_local_throttle: bool,
    ) {
        let now = Utc::now();
        let now_fixed = now.fixed_offset();
        let err = err.map(|e| redact_urls_in_text(&e));
        if let Err(db_err) = self
            .db
            .write_tx(|tx| {
                let err = err.clone();
                Box::pin(async move {
                    let Some(row) = indexers::Entity::find_by_id(indexer_id).one(tx).await? else {
                        return Ok::<_, CoreError>(());
                    };
                    let prev_q = row.total_queries.max(0);
                    let new_q = prev_q.saturating_add(1);
                    let prev_avg = i64::from(row.avg_response_ms.max(0));
                    let new_avg = ((prev_avg * prev_q + i64::from(latency_ms.max(0))) / new_q)
                        .clamp(0, i64::from(i32::MAX)) as i32;

                    let mut active: indexers::ActiveModel = row.clone().into();
                    active.total_queries = Set(new_q);
                    active.avg_response_ms = Set(new_avg);
                    active.last_checked_at = Set(Some(now_fixed));
                    active.updated_at = Set(now_fixed);
                    if ok {
                        active.consecutive_failures = Set(0);
                        active.last_error = Set(None);
                        active.backoff_until = Set(None);
                    } else if is_local_throttle {
                        active.last_error = Set(err);
                    } else {
                        let new_cf = row.consecutive_failures.saturating_add(1);
                        active.total_failures = Set(row.total_failures.saturating_add(1));
                        active.consecutive_failures = Set(new_cf);
                        active.last_error = Set(err);
                        if let Some(ra) = retry_after_secs {
                            let secs = i64::try_from(ra.clamp(1, 3600)).unwrap_or(60);
                            active.backoff_until =
                                Set(Some((now + Duration::seconds(secs)).fixed_offset()));
                        } else if new_cf >= 2 {
                            let shift = u32::try_from(new_cf - 2).unwrap_or(10).min(6);
                            let backoff_secs = (60i64.saturating_mul(1i64 << shift)).min(3600);
                            active.backoff_until =
                                Set(Some((now + Duration::seconds(backoff_secs)).fixed_offset()));
                        }
                    }
                    active.update(tx).await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await
        {
            tracing::warn!(
                indexer_id,
                error = %db_err,
                "Failed to persist indexer outcome telemetry"
            );
        }
    }
}

async fn insert_indexer_tags(
    tx: &sea_orm::DatabaseTransaction,
    indexer_id: i64,
    tag_ids: &[TagId],
) -> Result<(), CoreError> {
    if tag_ids.is_empty() {
        return Ok(());
    }
    for chunk in tag_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let models: Vec<indexer_tags::ActiveModel> = chunk
            .iter()
            .map(|tid| indexer_tags::ActiveModel {
                indexer_id: Set(indexer_id),
                tag_id: Set(tid.as_i64()),
            })
            .collect();
        indexer_tags::Entity::insert_many(models).exec(tx).await?;
    }
    Ok(())
}
