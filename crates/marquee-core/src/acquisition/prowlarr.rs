//! Prowlarr configuration persistence, origin-binding validation, connection testing, and sync.
//!
//! Owns `get_prowlarr_config`, `save_prowlarr_config`, `check_prowlarr_secret_origin_binding`,
//! `test_prowlarr_connection`, and `sync_prowlarr` on `AcquisitionService`.
//! Does *not* own Prowlarr HTTP wire calls (`marquee-integrations::indexers`) or scheduled job
//! wrapping (`acquisition::cdh::jobs`).
//! Invariants: updates `prowlarr.config` and `prowlarr.api_key` atomically in a single
//! advisory-locked `write_tx`, refuses origin/path reuse of stored keys (including partial backup
//! restore), preserves manual indexers/clients on name collisions, and merges only sync metadata.

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use marquee_db::{PgLockExt, acquire_tx_advisory_locks};
use marquee_db::entities::{indexers, settings};
use marquee_domain::{DownloadClientId, FreeleechMode};
use marquee_integrations::http::{redact_secrets_in_text, same_url_origin};
use marquee_integrations::indexers::{ProwlarrClient, is_prowlarr_proxy_url};
use sea_orm::EntityTrait;
use secrecy::{ExposeSecret, SecretString};
use tokio_util::sync::CancellationToken;

use crate::error::CoreError;

use super::AcquisitionService;
use super::indexers::caps_cache_key;
use super::types::{
    KEY_PROWLARR_API_KEY, KEY_PROWLARR_CONFIG, ProwlarrConfigStored, ProwlarrConfigView,
    ProwlarrSyncSummary, ProwlarrTestResult, SaveDownloadClientInput, SaveIndexerInput,
    SaveProwlarrConfigInput,
};
use super::validation::{
    MAX_PROWLARR_API_KEY_BYTES, clean_opt, matches_prowlarr_tag_filter, parse_prowlarr_tag_filter,
    validate_http_url_no_creds, validate_optional_api_secret,
};

fn normalized_url_path(raw: &str) -> Option<String> {
    url::Url::parse(raw.trim())
        .ok()
        .map(|u| u.path().trim_end_matches('/').to_string())
}

/// Validates origin/path binding between `prowlarr.config.base_url` and `prowlarr.api_key`.
///
/// Returns `Ok(true)` when `next.base_url` was cleared (caller should delete the stored key),
/// `Ok(false)` when keeping the stored key is safe, and `Err` if origin or path changed without
/// supplying a new API key.
pub fn check_prowlarr_secret_origin_binding(
    prev_base_url: &str,
    next_base_url: &str,
    has_stored_key: bool,
    incoming_key_present: bool,
) -> Result<bool, CoreError> {
    if incoming_key_present {
        return Ok(false);
    }
    let next_trim = next_base_url.trim();
    if next_trim.is_empty() {
        return Ok(has_stored_key);
    }
    if !has_stored_key {
        return Ok(false);
    }
    let prev_trim = prev_base_url.trim();
    if prev_trim.is_empty()
        || !same_url_origin(prev_trim, next_trim)
        || normalized_url_path(prev_trim) != normalized_url_path(next_trim)
    {
        return Err(CoreError::validation(
            "Changing Prowlarr base_url origin or path requires providing a new api_key or clearing it explicitly",
            Some("api_key"),
        ));
    }
    Ok(false)
}

impl AcquisitionService {
    pub(crate) async fn load_prowlarr_stored(&self) -> ProwlarrConfigStored {
        self.config_store
            .get_json::<ProwlarrConfigStored>(KEY_PROWLARR_CONFIG)
            .await
            .ok()
            .flatten()
            .map(|(_, v)| v)
            .unwrap_or_default()
    }

    pub async fn get_prowlarr_config(&self) -> Result<ProwlarrConfigView, CoreError> {
        let stored: ProwlarrConfigStored = self
            .config_store
            .get_json::<ProwlarrConfigStored>(KEY_PROWLARR_CONFIG)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default();
        let has_api_key = self
            .config_store
            .get_secret(KEY_PROWLARR_API_KEY)
            .await?
            .is_some_and(|s| !s.expose_secret().trim().is_empty());
        Ok(ProwlarrConfigView {
            base_url: stored.base_url,
            has_api_key,
            sync_indexers: stored.sync_indexers,
            sync_download_clients: stored.sync_download_clients,
            tag_filter: stored.tag_filter,
            last_synced_at: stored.last_synced_at,
        })
    }

    pub async fn save_prowlarr_config(
        &self,
        input: SaveProwlarrConfigInput,
    ) -> Result<ProwlarrConfigView, CoreError> {
        let raw_url = input.base_url.trim();
        let url = if raw_url.is_empty() {
            String::new()
        } else {
            validate_http_url_no_creds(raw_url, "base_url")?
        };
        let key_explicit_clear = input
            .api_key
            .as_ref()
            .is_some_and(|s| s.expose_secret().trim().is_empty());
        let validated_key = validate_optional_api_secret(
            input.api_key.as_ref().map(|s| s.expose_secret()),
            "api_key",
            MAX_PROWLARR_API_KEY_BYTES,
        )?;
        let tag_filter = clean_opt(Some(input.tag_filter), 255).unwrap_or_default();
        let config_store = self.config_store.clone();
        let sync_indexers = input.sync_indexers;
        let sync_download_clients = input.sync_download_clients;

        self.db
            .write_tx(|tx| {
                let config_store = config_store.clone();
                let url = url.clone();
                let validated_key = validated_key.clone();
                let tag_filter = tag_filter.clone();
                Box::pin(async move {
                    acquire_tx_advisory_locks(
                        tx,
                        &["setting:prowlarr.config", "setting:prowlarr.api_key"],
                    )
                    .await?;
                    let existing: ProwlarrConfigStored = config_store
                        .get_json_tx(tx, KEY_PROWLARR_CONFIG)
                        .await?
                        .unwrap_or_default();
                    let has_stored_key = config_store
                        .get_secret_tx(tx, KEY_PROWLARR_API_KEY)
                        .await?
                        .is_some_and(|s| !s.expose_secret().trim().is_empty());

                    let should_clear_key = key_explicit_clear
                        || check_prowlarr_secret_origin_binding(
                            &existing.base_url,
                            &url,
                            has_stored_key && !key_explicit_clear,
                            validated_key.is_some(),
                        )?;

                    let stored = ProwlarrConfigStored {
                        base_url: url,
                        sync_indexers,
                        sync_download_clients,
                        tag_filter,
                        last_synced_at: existing.last_synced_at,
                        synced_indexer_ids: existing.synced_indexer_ids,
                        synced_download_client_ids: existing.synced_download_client_ids,
                    };
                    config_store
                        .upsert_json_tx(tx, KEY_PROWLARR_CONFIG, &stored, 1)
                        .await?;
                    if let Some(key) = validated_key {
                        let secret = SecretString::from(key);
                        config_store
                            .upsert_secret_tx(tx, KEY_PROWLARR_API_KEY, &secret, 1)
                            .await?;
                    } else if should_clear_key {
                        settings::Entity::delete_by_id(KEY_PROWLARR_API_KEY.to_string())
                            .exec(tx)
                            .await?;
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        self.config_store
            .invalidate_keys(&[KEY_PROWLARR_CONFIG, KEY_PROWLARR_API_KEY])
            .await;
        self.get_prowlarr_config().await
    }

    async fn resolve_prowlarr_client(
        &self,
        base_url: Option<&str>,
        api_key: Option<&SecretString>,
    ) -> Result<(ProwlarrClient, String, SecretString), CoreError> {
        let stored: ProwlarrConfigStored = self
            .config_store
            .get_json::<ProwlarrConfigStored>(KEY_PROWLARR_CONFIG)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default();
        let raw_url = base_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| stored.base_url.clone());
        if raw_url.is_empty() {
            return Err(CoreError::validation(
                "Prowlarr Base URL is required",
                Some("base_url"),
            ));
        }
        let resolved_url = validate_http_url_no_creds(&raw_url, "base_url")?;
        let validated_key = validate_optional_api_secret(
            api_key.map(|s| s.expose_secret()),
            "api_key",
            MAX_PROWLARR_API_KEY_BYTES,
        )?;
        let secret = match validated_key {
            Some(k) => SecretString::from(k),
            None => {
                if stored.base_url.trim().is_empty()
                    || !same_url_origin(&stored.base_url, &resolved_url)
                    || normalized_url_path(&stored.base_url) != normalized_url_path(&resolved_url)
                {
                    return Err(CoreError::validation(
                        "Testing or syncing Prowlarr against a different base_url origin or path requires providing api_key explicitly",
                        Some("api_key"),
                    ));
                }
                self.config_store
                    .get_secret(KEY_PROWLARR_API_KEY)
                    .await?
                    .filter(|s| !s.expose_secret().trim().is_empty())
                    .ok_or_else(|| {
                        CoreError::validation("Prowlarr API key is required", Some("api_key"))
                    })?
            }
        };
        let client = ProwlarrClient::new(
            self.http_factory.clone(),
            &resolved_url,
            secret.clone(),
            false,
        )
        .map_err(|e| CoreError::validation(e.to_string(), Some("base_url")))?
        .with_resilience(self.http_resilience.clone());
        Ok((client, resolved_url, secret))
    }

    pub async fn test_prowlarr_connection(
        &self,
        base_url: Option<&str>,
        api_key: Option<&SecretString>,
    ) -> Result<ProwlarrTestResult, CoreError> {
        let (client, _, _) = self.resolve_prowlarr_client(base_url, api_key).await?;
        let snapshot = client.fetch_snapshot().await.map_err(|e| {
            CoreError::BadRequest(format!(
                "Prowlarr connection failed: {}",
                redact_secrets_in_text(&e.to_string())
            ))
        })?;
        Ok(ProwlarrTestResult {
            ok: true,
            app_name: snapshot.status.app_name,
            version: snapshot.status.version,
            indexer_count: snapshot.indexers.len(),
            download_client_count: snapshot.download_clients.len(),
        })
    }

    pub async fn sync_prowlarr(
        &self,
        base_url: Option<&str>,
        api_key: Option<&SecretString>,
        sync_indexers: Option<bool>,
        sync_download_clients: Option<bool>,
    ) -> Result<ProwlarrSyncSummary, CoreError> {
        self.sync_prowlarr_with_cancel(
            base_url,
            api_key,
            sync_indexers,
            sync_download_clients,
            None,
        )
        .await
    }

    pub async fn sync_prowlarr_with_cancel(
        &self,
        base_url: Option<&str>,
        api_key: Option<&SecretString>,
        sync_indexers: Option<bool>,
        sync_download_clients: Option<bool>,
        cancel: Option<&CancellationToken>,
    ) -> Result<ProwlarrSyncSummary, CoreError> {
        let (client, synced_base_url, prowlarr_key) =
            self.resolve_prowlarr_client(base_url, api_key).await?;
        let initial_stored: ProwlarrConfigStored = self.load_prowlarr_stored().await;
        let do_indexers = sync_indexers.unwrap_or(initial_stored.sync_indexers);
        let do_clients = sync_download_clients.unwrap_or(initial_stored.sync_download_clients);
        let filter_tags = parse_prowlarr_tag_filter(&initial_stored.tag_filter);

        let snapshot = client.fetch_snapshot().await.map_err(|e| {
            CoreError::BadRequest(format!(
                "Prowlarr sync failed: {}",
                redact_secrets_in_text(&e.to_string())
            ))
        })?;

        let mut summary = ProwlarrSyncSummary {
            indexers_created: 0,
            indexers_updated: 0,
            download_clients_created: 0,
            download_clients_updated: 0,
            warnings: snapshot
                .warnings
                .into_iter()
                .map(|w| redact_secrets_in_text(&w))
                .collect(),
        };

        let mut synced_indexer_ids: HashSet<i64> =
            initial_stored.synced_indexer_ids.iter().copied().collect();
        let mut synced_client_ids: HashSet<i64> = initial_stored
            .synced_download_client_ids
            .iter()
            .copied()
            .collect();
        let mut touched_indexer_ids: HashSet<i64> = HashSet::new();
        let mut cancelled = cancel.is_some_and(CancellationToken::is_cancelled);

        if do_indexers && !cancelled {
            let mut existing = self.list_indexers().await?;
            let live_idx_ids: HashSet<i64> = existing.iter().map(|e| e.id.as_i64()).collect();
            // Prune deleted indexer IDs immediately.
            synced_indexer_ids.retain(|id| live_idx_ids.contains(id));

            let raw_rows: HashMap<i64, indexers::Model> = indexers::Entity::find()
                .all(self.db.read().conn())
                .await?
                .into_iter()
                .map(|r| (r.id, r))
                .collect();

            for remote in snapshot.indexers {
                if cancel.is_some_and(CancellationToken::is_cancelled) {
                    cancelled = true;
                    break;
                }
                if !matches_prowlarr_tag_filter(&filter_tags, &remote.prowlarr_remote_labels) {
                    continue;
                }
                // Match by Prowlarr proxy URL first, then Prowlarr-owned name. Never hijack a manual indexer.
                let matched_idx = existing
                    .iter()
                    .position(|e| e.base_url.eq_ignore_ascii_case(&remote.proxy_url))
                    .or_else(|| {
                        existing.iter().position(|e| {
                            e.name.eq_ignore_ascii_case(&remote.name)
                                && (synced_indexer_ids.contains(&e.id.as_i64())
                                    || is_prowlarr_proxy_url(&e.base_url, &synced_base_url))
                        })
                    });
                if matched_idx.is_none()
                    && existing
                        .iter()
                        .any(|e| e.name.eq_ignore_ascii_case(&remote.name))
                {
                    summary.warnings.push(format!(
                        "Skipped Prowlarr indexer '{}': a manual indexer with the same name already exists",
                        remote.name
                    ));
                    continue;
                }
                let matched = matched_idx.map(|i| &existing[i]);
                let input = SaveIndexerInput {
                    name: remote.name.clone(),
                    protocol: remote.protocol,
                    base_url: remote.proxy_url.clone(),
                    api_path: Some("/api".to_string()),
                    api_key: Some(prowlarr_key.clone()),
                    categories: remote.categories,
                    enabled: remote.enabled,
                    enable_rss: matched.is_none_or(|m| m.enable_rss),
                    enable_interactive_search: matched.is_none_or(|m| m.enable_interactive_search),
                    enable_automatic_search: matched.is_none_or(|m| m.enable_automatic_search),
                    priority: remote.priority,
                    rate_limit_per_min: matched.map_or(30, |m| m.rate_limit_per_min),
                    minimum_seeders: remote.minimum_seeders,
                    download_client_id: matched.and_then(|m| m.download_client_id),
                    additional_params: matched.and_then(|m| {
                        raw_rows
                            .get(&m.id.as_i64())
                            .and_then(|r| r.additional_params.clone())
                    }),
                    retention_days: matched.and_then(|m| m.retention_days),
                    allow_insecure_tls: matched.is_some_and(|m| m.allow_insecure_tls),
                    use_proxy: matched.is_some_and(|m| m.use_proxy),
                    seed_ratio_limit: matched.and_then(|m| m.seed_ratio_limit),
                    seed_time_limit_mins: matched.and_then(|m| m.seed_time_limit_mins),
                    season_pack_seed_time_mins: matched.and_then(|m| m.season_pack_seed_time_mins),
                    freeleech_mode: matched
                        .map(|m| m.freeleech_mode)
                        .unwrap_or(FreeleechMode::None),
                    skip_stalled_strikes: matched.is_some_and(|m| m.skip_stalled_strikes),
                    tag_ids: matched.map(|m| m.tag_ids.clone()).unwrap_or_default(),
                };
                let remote_caps = remote.capabilities;
                if let Some(pos) = matched_idx {
                    let target_id = existing[pos].id;
                    // Mark matched live indexers before attempting update so a partial failure
                    // (e.g. origin-binding rejection or name swap conflict) never disables them
                    // during the orphan sweep below.
                    touched_indexer_ids.insert(target_id.as_i64());
                    match self.update_indexer(target_id, input).await {
                        Ok(updated) => {
                            if let Some(caps) = remote_caps
                                && let Ok(Some(row)) = indexers::Entity::find_by_id(updated.id.as_i64())
                                    .one(self.db.read().conn())
                                    .await
                            {
                                self.indexer_caps_cache
                                    .insert(caps_cache_key(&row), Some(caps))
                                    .await;
                            }
                            summary.indexers_updated += 1;
                            synced_indexer_ids.insert(updated.id.as_i64());
                            existing[pos] = updated;
                        }
                        Err(e) => summary.warnings.push(format!(
                            "Failed updating '{}': {}",
                            remote.name,
                            redact_secrets_in_text(&e.to_string())
                        )),
                    }
                } else {
                    match self.create_indexer(input).await {
                        Ok(created) => {
                            if let Some(caps) = remote_caps
                                && let Ok(Some(row)) = indexers::Entity::find_by_id(created.id.as_i64())
                                    .one(self.db.read().conn())
                                    .await
                            {
                                self.indexer_caps_cache
                                    .insert(caps_cache_key(&row), Some(caps))
                                    .await;
                            }
                            summary.indexers_created += 1;
                            synced_indexer_ids.insert(created.id.as_i64());
                            touched_indexer_ids.insert(created.id.as_i64());
                            existing.push(created);
                        }
                        Err(e) => summary.warnings.push(format!(
                            "Failed creating '{}': {}",
                            remote.name,
                            redact_secrets_in_text(&e.to_string())
                        )),
                    }
                }
            }

            // Disable previously synced indexers removed from Prowlarr (only on clean, non-cancelled sync).
            if !cancelled {
                let orphans: Vec<i64> = synced_indexer_ids
                    .iter()
                    .copied()
                    .filter(|id| !touched_indexer_ids.contains(id))
                    .collect();
                for orphan_id in orphans {
                    let res = self
                        .db
                        .write_tx(|tx| {
                            Box::pin(async move {
                                use sea_orm::{ActiveModelTrait, Set};
                                if let Some(row) = indexers::Entity::find_by_id(orphan_id)
                                    .lock_exclusive_pg(tx)
                                    .one(tx)
                                    .await?
                                    && row.enabled
                                {
                                    let prev_key = caps_cache_key(&row);
                                    let mut am: indexers::ActiveModel = row.into();
                                    am.enabled = Set(false);
                                    am.updated_at = Set(Utc::now().fixed_offset());
                                    am.update(tx).await?;
                                    return Ok::<_, CoreError>(Some(prev_key));
                                }
                                Ok::<_, CoreError>(None)
                            })
                        })
                        .await;
                    match res {
                        Ok(Some(prev_key)) => {
                            self.indexer_caps_cache.invalidate(&prev_key).await;
                        }
                        Ok(None) => {}
                        Err(err) => {
                            tracing::warn!(
                                indexer_id = orphan_id,
                                error = %redact_secrets_in_text(&err.to_string()),
                                "Failed to disable orphaned Prowlarr indexer"
                            );
                        }
                    }
                }
            }
        }

        if do_clients && !cancelled {
            let mut existing = self.list_download_clients().await?;
            let live_dc_ids: HashSet<i64> = existing.iter().map(|e| e.id.as_i64()).collect();
            synced_client_ids.retain(|id| live_dc_ids.contains(id));

            for remote in snapshot.download_clients {
                if cancel.is_some_and(CancellationToken::is_cancelled) {
                    cancelled = true;
                    break;
                }
                if !matches_prowlarr_tag_filter(&filter_tags, &remote.prowlarr_remote_labels) {
                    continue;
                }
                let matched_idx = existing.iter().position(|e| {
                    e.name.eq_ignore_ascii_case(&remote.name)
                        && synced_client_ids.contains(&e.id.as_i64())
                });
                if matched_idx.is_none()
                    && existing
                        .iter()
                        .any(|e| e.name.eq_ignore_ascii_case(&remote.name))
                {
                    summary.warnings.push(format!(
                        "Skipped Prowlarr download client '{}': a manual client with the same name already exists",
                        remote.name
                    ));
                    continue;
                }
                let matched = matched_idx.map(|i| &existing[i]);
                let secret = if remote.secret_was_masked {
                    None
                } else {
                    // Explicit empty string clears the stored secret when Prowlarr removed it.
                    Some(
                        remote
                            .secret
                            .map(|s| s.expose_secret().to_string())
                            .unwrap_or_default(),
                    )
                };
                let input = SaveDownloadClientInput {
                    name: remote.name.clone(),
                    client_type: remote.client_type,
                    base_url: remote.base_url,
                    username: remote.username,
                    secret,
                    category_movies: Some(remote.movie_category),
                    category_tv: Some(remote.tv_category),
                    category_anime: Some(remote.anime_category),
                    priority: remote.priority,
                    enabled: remote.enabled,
                    remove_completed: matched.is_none_or(|m| m.remove_completed),
                    remove_failed: matched.is_none_or(|m| m.remove_failed),
                    add_paused: remote.add_paused,
                    ignore_tls_errors: matched.is_some_and(|m| m.ignore_tls_errors),
                    seed_relocate_path: matched.and_then(|m| m.seed_relocate_path.clone()),
                    options: matched.map(|m| m.options.clone()).unwrap_or_default(),
                    tag_ids: matched.map(|m| m.tag_ids.clone()).unwrap_or_default(),
                };
                if let Some(pos) = matched_idx {
                    let target_id: DownloadClientId = existing[pos].id;
                    match self.update_download_client(target_id, input).await {
                        Ok(updated) => {
                            summary.download_clients_updated += 1;
                            synced_client_ids.insert(updated.id.as_i64());
                            existing[pos] = updated;
                        }
                        Err(e) => summary.warnings.push(format!(
                            "Failed updating client '{}': {}",
                            remote.name,
                            redact_secrets_in_text(&e.to_string())
                        )),
                    }
                } else {
                    match self.create_download_client(input).await {
                        Ok(created) => {
                            summary.download_clients_created += 1;
                            synced_client_ids.insert(created.id.as_i64());
                            existing.push(created);
                        }
                        Err(e) => summary.warnings.push(format!(
                            "Failed creating client '{}': {}",
                            remote.name,
                            redact_secrets_in_text(&e.to_string())
                        )),
                    }
                }
            }
        }

        // Merge only sync metadata inside an advisory-locked TX, refusing to clobber concurrent
        // admin changes to `base_url`, `tag_filter`, or sync flags.
        let config_store = self.config_store.clone();
        let mut final_idx_ids: Vec<i64> = synced_indexer_ids.into_iter().collect();
        final_idx_ids.sort_unstable();
        let mut final_dc_ids: Vec<i64> = synced_client_ids.into_iter().collect();
        final_dc_ids.sort_unstable();
        let merge_res = self
            .db
            .write_tx(|tx| {
                let config_store = config_store.clone();
                let synced_base_url = synced_base_url.clone();
                let final_idx_ids = final_idx_ids.clone();
                let final_dc_ids = final_dc_ids.clone();
                Box::pin(async move {
                    acquire_tx_advisory_locks(tx, &["setting:prowlarr.config"]).await?;
                    let mut live: ProwlarrConfigStored = config_store
                        .get_json_tx(tx, KEY_PROWLARR_CONFIG)
                        .await?
                        .unwrap_or_default();
                    if !live.base_url.trim().is_empty()
                        && (!same_url_origin(&live.base_url, &synced_base_url)
                            || normalized_url_path(&live.base_url)
                                != normalized_url_path(&synced_base_url))
                    {
                        return Ok::<_, CoreError>(false);
                    }
                    live.last_synced_at = Some(Utc::now());
                    live.synced_indexer_ids = final_idx_ids;
                    live.synced_download_client_ids = final_dc_ids;
                    config_store
                        .upsert_json_tx(tx, KEY_PROWLARR_CONFIG, &live, 1)
                        .await?;
                    Ok::<_, CoreError>(true)
                })
            })
            .await;
        match merge_res {
            Ok(true) => {
                self.config_store
                    .invalidate_keys(&[KEY_PROWLARR_CONFIG])
                    .await;
            }
            Ok(false) => {
                summary.warnings.push(
                    "Prowlarr base_url changed during sync; sync metadata was not overwritten"
                        .to_string(),
                );
            }
            Err(err) => {
                tracing::warn!(error = %err, "Failed to persist Prowlarr sync metadata");
            }
        }

        if cancelled {
            return Err(CoreError::External("Prowlarr sync cancelled".to_string()));
        }
        Ok(summary)
    }
}
