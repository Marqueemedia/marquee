//! Indexer CRUD operations (`list_indexers`, `get_indexer`, `create_indexer`, `update_indexer`,
//! `delete_indexer`) and submodule wiring for `crypto`, `probe`, and `health`.
//!
//! Does *not* own live connection probing (`indexers::probe`), telemetry updates (`indexers::health`),
//! or Prowlarr sync (`acquisition::prowlarr`).
//! Invariants: locks rows with `lock_exclusive_pg(tx)` on update, enforces
//! `ensure_indexer_secret_reuse_allowed`, validates categories/secrets/bounds, and encrypts
//! API keys, `TorrentRss` URLs, and `additional_params` with per-row AAD.

mod crypto;
mod health;
mod probe;

use std::collections::HashMap;

use chrono::Utc;
use marquee_db::PgLockExt;
use marquee_db::entities::{download_clients, indexer_tags, indexers};
use marquee_domain::{DownloadClientId, IndexerId, IndexerProtocol, TagId};
use marquee_integrations::http::{redact_additional_params, redact_url_secrets, same_url_origin};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set};
use secrecy::ExposeSecret;

use crate::error::{CoreError, is_unique_violation};

use super::types::{IndexerView, SaveIndexerInput};
use super::validation::{
    MAX_GENERAL_API_SECRET_BYTES, SQL_IN_CHUNK_SIZE, dedup_tag_ids, ensure_tags_exist,
    is_prowlarr_indexer, redact_display_url, validate_additional_params, validate_api_path,
    validate_indexer_categories, validate_indexer_url, validate_optional_api_secret,
    validate_required_name, validate_seed_ratio_limit,
};
use super::{
    AcquisitionService, aad_indexer, aad_indexer_additional_params, aad_indexer_base_url,
};

use self::crypto::{
    ENC_PREFIX, decrypt_optional_prefixed, decrypt_prefixed, encrypt_prefixed,
    ensure_indexer_secret_reuse_allowed,
};
pub(crate) use self::probe::caps_cache_key;

impl AcquisitionService {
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
        Ok(rows
            .into_iter()
            .map(|r| {
                let tag_ids = tags_map.remove(&r.id).unwrap_or_default();
                let mut v = self.indexer_model_to_view(r, tag_ids);
                if is_prowlarr_indexer(&v, &prowlarr.synced_indexer_ids, &prowlarr.base_url) {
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
        let mut v = self.indexer_model_to_view(row, tag_ids);
        if is_prowlarr_indexer(&v, &prowlarr.synced_indexer_ids, &prowlarr.base_url) {
            v.source = "prowlarr".to_string();
        }
        Ok(v)
    }

    pub async fn create_indexer(&self, input: SaveIndexerInput) -> Result<IndexerView, CoreError> {
        let name = validate_required_name(&input.name, 128, "name")?;
        let base_url = validate_indexer_url(input.protocol, &input.base_url)?;
        let raw_key = validate_optional_api_secret(
            input.api_key.as_ref().map(|s| s.expose_secret()),
            "api_key",
            MAX_GENERAL_API_SECRET_BYTES,
        )?;
        let categories = validate_indexer_categories(&input.categories)?;
        let cats_json = serde_json::to_string(&categories).unwrap_or_else(|_| "[]".into());
        let api_path = validate_api_path(input.api_path.as_deref())?;
        let additional_params = validate_additional_params(input.additional_params.as_deref())?;
        let seed_ratio_limit = validate_seed_ratio_limit(input.seed_ratio_limit)?;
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
                        priority: Set(input.priority.clamp(1, 1000)),
                        rate_limit_per_min: Set(input.rate_limit_per_min.clamp(1, 10_000)),
                        minimum_seeders: Set(input.minimum_seeders.clamp(0, 100_000)),
                        use_proxy: Set(input.use_proxy),
                        download_client_id: Set(
                            input.download_client_id.map(DownloadClientId::as_i64)
                        ),
                        api_path: Set(api_path),
                        additional_params: Set(None),
                        retention_days: Set(input.retention_days.filter(|&d| d >= 0).map(|d| d.min(36_500))),
                        allow_insecure_tls: Set(input.allow_insecure_tls),
                        total_queries: Set(0),
                        total_failures: Set(0),
                        consecutive_failures: Set(0),
                        avg_response_ms: Set(0),
                        last_error: Set(None),
                        backoff_until: Set(None),
                        last_checked_at: Set(None),
                        seed_ratio_limit: Set(seed_ratio_limit),
                        seed_time_limit_mins: Set(input.seed_time_limit_mins.filter(|&m| m >= 0).map(|m| m.min(5_256_000))),
                        season_pack_seed_time_mins: Set(input.season_pack_seed_time_mins.filter(|&m| m >= 0).map(|m| m.min(5_256_000))),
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
        let new_key_op: Option<Option<String>> = match input.api_key.as_ref() {
            None => None,
            Some(raw) if raw.expose_secret().trim().is_empty() => Some(None),
            Some(raw) => {
                let clean = validate_optional_api_secret(
                    Some(raw.expose_secret()),
                    "api_key",
                    MAX_GENERAL_API_SECRET_BYTES,
                )?
                .expect("non-empty secret validated");
                Some(Some(
                    self.secret_key
                        .encrypt_with_aad(&clean, &aad_indexer(id.as_i64()))?,
                ))
            }
        };
        let categories = validate_indexer_categories(&input.categories)?;
        let cats_json = serde_json::to_string(&categories).unwrap_or_else(|_| "[]".into());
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
        let seed_ratio_limit = validate_seed_ratio_limit(input.seed_ratio_limit)?;
        let dedup_tags = dedup_tag_ids(&input.tag_ids);
        let now = Utc::now().fixed_offset();
        let secret_key = self.secret_key.clone();

        let (prev_updated_at, saved) = self
            .db
            .write_tx_retry(|tx| {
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
                    let Some(row) = indexers::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Indexer {} not found",
                            id.as_i64()
                        )));
                    };
                    let prev_updated_at = row.updated_at.timestamp_micros();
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
                    let mut reused_base_url = false;
                    let effective_base_url = if origin_matches
                        && (base_url == redact_url_secrets(&existing_base_url)
                            || base_url == redact_display_url(&existing_base_url))
                    {
                        if existing_base_url != base_url {
                            reused_base_url = true;
                        }
                        existing_base_url.clone()
                    } else {
                        base_url.clone()
                    };

                    if reused_base_url {
                        ensure_indexer_secret_reuse_allowed(
                            &row,
                            &existing_base_url,
                            input.protocol,
                            &effective_base_url,
                            &api_path,
                            input.allow_insecure_tls,
                            "base_url",
                            "Updating indexer",
                        )?;
                    }
                    if new_key_op.is_none() && row.api_key_enc.is_some() {
                        ensure_indexer_secret_reuse_allowed(
                            &row,
                            &existing_base_url,
                            input.protocol,
                            &effective_base_url,
                            &api_path,
                            input.allow_insecure_tls,
                            "api_key",
                            "Updating indexer",
                        )?;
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
                        ensure_indexer_secret_reuse_allowed(
                            &row,
                            &existing_base_url,
                            input.protocol,
                            &effective_base_url,
                            &api_path,
                            input.allow_insecure_tls,
                            "additional_params",
                            "Updating indexer",
                        )?;
                        existing_additional_params.clone()
                    } else {
                        match (&validated_additional_params, &existing_additional_params) {
                            (Some(submitted), Some(existing_plain))
                                if redact_additional_params(existing_plain) == *submitted =>
                            {
                                if existing_plain != submitted {
                                    ensure_indexer_secret_reuse_allowed(
                                        &row,
                                        &existing_base_url,
                                        input.protocol,
                                        &effective_base_url,
                                        &api_path,
                                        input.allow_insecure_tls,
                                        "additional_params",
                                        "Updating indexer",
                                    )?;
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
                    active.priority = Set(input.priority.clamp(1, 1000));
                    active.rate_limit_per_min = Set(input.rate_limit_per_min.clamp(1, 10_000));
                    active.minimum_seeders = Set(input.minimum_seeders.clamp(0, 100_000));
                    active.use_proxy = Set(input.use_proxy);
                    active.download_client_id =
                        Set(input.download_client_id.map(DownloadClientId::as_i64));
                    active.api_path = Set(api_path);
                    active.additional_params = Set(stored_additional_params);
                    active.retention_days = Set(input.retention_days.filter(|&d| d >= 0).map(|d| d.min(36_500)));
                    active.allow_insecure_tls = Set(input.allow_insecure_tls);
                    active.seed_ratio_limit = Set(seed_ratio_limit);
                    active.seed_time_limit_mins =
                        Set(input.seed_time_limit_mins.filter(|&m| m >= 0).map(|m| m.min(5_256_000)));
                    active.season_pack_seed_time_mins =
                        Set(input.season_pack_seed_time_mins.filter(|&m| m >= 0).map(|m| m.min(5_256_000)));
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

                    {
                        let existing_tags: std::collections::BTreeSet<i64> =
                            indexer_tags::Entity::find()
                                .select_only()
                                .column(indexer_tags::Column::TagId)
                                .filter(indexer_tags::Column::IndexerId.eq(updated.id))
                                .into_tuple::<i64>()
                                .all(tx)
                                .await?
                                .into_iter()
                                .collect();
                        let desired_tags: std::collections::BTreeSet<i64> =
                            dedup_tags.iter().map(|t| t.as_i64()).collect();
                        let removed: Vec<i64> =
                            existing_tags.difference(&desired_tags).copied().collect();
                        for chunk in removed.chunks(400) {
                            indexer_tags::Entity::delete_many()
                                .filter(indexer_tags::Column::IndexerId.eq(updated.id))
                                .filter(indexer_tags::Column::TagId.is_in(chunk.to_vec()))
                                .exec(tx)
                                .await?;
                        }
                        let added: Vec<TagId> = desired_tags
                            .difference(&existing_tags)
                            .copied()
                            .map(TagId::new)
                            .collect();
                        if !added.is_empty() {
                            insert_indexer_tags(tx, updated.id, &added).await?;
                        }
                    }
                    Ok::<_, CoreError>((prev_updated_at, updated))
                })
            })
            .await?;

        self.indexer_caps_cache
            .invalidate(&(saved.id, prev_updated_at))
            .await;
        Ok(self.indexer_model_to_view(saved, dedup_tags))
    }

    pub async fn delete_indexer(&self, id: IndexerId) -> Result<(), CoreError> {
        let deleted_updated_at = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let Some(existing) = indexers::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Indexer {} not found",
                            id.as_i64()
                        )));
                    };
                    let ts = existing.updated_at.timestamp_micros();
                    indexers::Entity::delete_by_id(id.as_i64()).exec(tx).await?;
                    Ok::<_, CoreError>(ts)
                })
            })
            .await?;
        self.indexer_caps_cache
            .invalidate(&(id.as_i64(), deleted_updated_at))
            .await;
        Ok(())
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
