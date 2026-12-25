//! Prowlarr configuration persistence, connection testing, and one-way indexer/client sync.
//!
//! Owns `get_prowlarr_config`, `save_prowlarr_config`, `test_prowlarr_connection`, and
//! `sync_prowlarr` on `AcquisitionService`. Does *not* own Prowlarr HTTP wire calls
//! (`marquee-integrations::indexers`) or scheduled job wrapping (`acquisition::cdh::jobs`).
//! Invariants: requires an explicit `api_key` when changing origin (anti-credential-exfiltration) and redacts URLs in errors.

use std::collections::HashMap;

use chrono::Utc;
use marquee_db::entities::indexers;
use marquee_domain::FreeleechMode;
use marquee_integrations::http::{redact_urls_in_text, same_url_origin};
use marquee_integrations::indexers::ProwlarrClient;
use sea_orm::EntityTrait;
use secrecy::{ExposeSecret, SecretString};

use crate::error::CoreError;

use super::AcquisitionService;
use super::types::{
    KEY_PROWLARR_API_KEY, KEY_PROWLARR_CONFIG, ProwlarrConfigStored, ProwlarrConfigView,
    ProwlarrSyncSummary, ProwlarrTestResult, SaveDownloadClientInput, SaveIndexerInput,
    SaveProwlarrConfigInput,
};
use super::validation::{
    clean_opt, matches_prowlarr_tag_filter, parse_prowlarr_tag_filter, validate_http_url_no_creds,
};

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
        let existing: ProwlarrConfigStored = self
            .config_store
            .get_json::<ProwlarrConfigStored>(KEY_PROWLARR_CONFIG)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default();
        let new_api_key = input
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(str::to_string);

        if new_api_key.is_none() && !url.is_empty() {
            let has_stored_key = self
                .config_store
                .get_secret(KEY_PROWLARR_API_KEY)
                .await?
                .is_some_and(|s| !s.expose_secret().trim().is_empty());
            if has_stored_key
                && (existing.base_url.trim().is_empty()
                    || !same_url_origin(&existing.base_url, &url))
            {
                return Err(CoreError::validation(
                    "Changing Prowlarr base_url origin requires providing a new api_key",
                    Some("api_key"),
                ));
            }
        }

        let tag_filter = clean_opt(Some(input.tag_filter), 255).unwrap_or_default();
        let stored = ProwlarrConfigStored {
            base_url: url,
            sync_indexers: input.sync_indexers,
            sync_download_clients: input.sync_download_clients,
            tag_filter,
            last_synced_at: existing.last_synced_at,
            synced_indexer_ids: existing.synced_indexer_ids,
            synced_download_client_ids: existing.synced_download_client_ids,
        };
        self.config_store
            .set_json(KEY_PROWLARR_CONFIG, &stored, 1)
            .await?;
        if let Some(key) = new_api_key {
            let secret = SecretString::new(key.into());
            self.config_store
                .set_secret(KEY_PROWLARR_API_KEY, &secret, 1)
                .await?;
        }
        self.get_prowlarr_config().await
    }

    async fn resolve_prowlarr_client(
        &self,
        base_url: Option<&str>,
        api_key: Option<&str>,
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
        let secret = match api_key.map(str::trim).filter(|s| !s.is_empty()) {
            Some(k) => SecretString::new(k.to_string().into()),
            None => {
                if stored.base_url.trim().is_empty()
                    || !same_url_origin(&stored.base_url, &resolved_url)
                {
                    return Err(CoreError::validation(
                        "Testing or syncing Prowlarr against a different base_url origin requires providing api_key explicitly",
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
        api_key: Option<&str>,
    ) -> Result<ProwlarrTestResult, CoreError> {
        let (client, _, _) = self.resolve_prowlarr_client(base_url, api_key).await?;
        let snapshot = client.fetch_snapshot().await.map_err(|e| {
            CoreError::BadRequest(format!(
                "Prowlarr connection failed: {}",
                redact_urls_in_text(&e.to_string())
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
        api_key: Option<&str>,
        sync_indexers: Option<bool>,
        sync_download_clients: Option<bool>,
    ) -> Result<ProwlarrSyncSummary, CoreError> {
        let (client, _, prowlarr_key) = self.resolve_prowlarr_client(base_url, api_key).await?;
        let mut stored: ProwlarrConfigStored = self
            .config_store
            .get_json::<ProwlarrConfigStored>(KEY_PROWLARR_CONFIG)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default();
        let do_indexers = sync_indexers.unwrap_or(stored.sync_indexers);
        let do_clients = sync_download_clients.unwrap_or(stored.sync_download_clients);
        let filter_tags = parse_prowlarr_tag_filter(&stored.tag_filter);

        let snapshot = client.fetch_snapshot().await.map_err(|e| {
            CoreError::BadRequest(format!(
                "Prowlarr sync failed: {}",
                redact_urls_in_text(&e.to_string())
            ))
        })?;

        let mut summary = ProwlarrSyncSummary {
            indexers_created: 0,
            indexers_updated: 0,
            download_clients_created: 0,
            download_clients_updated: 0,
            warnings: snapshot.warnings,
        };

        if do_indexers {
            let existing = self.list_indexers().await?;
            // Load raw (unredacted) additional_params so syncing never overwrites secrets with REDACTED.
            let raw_additional_params: HashMap<i64, Option<String>> = indexers::Entity::find()
                .all(self.db.read().conn())
                .await?
                .into_iter()
                .map(|r| (r.id, r.additional_params))
                .collect();

            for remote in snapshot.indexers {
                if !matches_prowlarr_tag_filter(&filter_tags, &remote.prowlarr_remote_labels) {
                    continue;
                }
                let matched = existing.iter().find(|e| {
                    e.base_url.eq_ignore_ascii_case(&remote.proxy_url)
                        || e.name.eq_ignore_ascii_case(&remote.name)
                });
                let input = SaveIndexerInput {
                    name: remote.name.clone(),
                    protocol: remote.protocol,
                    base_url: remote.proxy_url.clone(),
                    api_path: Some("/api".to_string()),
                    api_key: Some(prowlarr_key.expose_secret().to_string()),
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
                        raw_additional_params
                            .get(&m.id.as_i64())
                            .cloned()
                            .flatten()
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
                if let Some(m) = matched {
                    match self.update_indexer(m.id, input).await {
                        Ok(updated) => {
                            if let Some(caps) = remote_caps {
                                self.indexer_caps_cache
                                    .insert(updated.id.as_i64(), Some(caps))
                                    .await;
                            }
                            summary.indexers_updated += 1;
                            if !stored.synced_indexer_ids.contains(&updated.id.as_i64()) {
                                stored.synced_indexer_ids.push(updated.id.as_i64());
                            }
                        }
                        Err(e) => summary
                            .warnings
                            .push(format!("Failed updating '{}': {e}", remote.name)),
                    }
                } else {
                    match self.create_indexer(input).await {
                        Ok(created) => {
                            if let Some(caps) = remote_caps {
                                self.indexer_caps_cache
                                    .insert(created.id.as_i64(), Some(caps))
                                    .await;
                            }
                            summary.indexers_created += 1;
                            if !stored.synced_indexer_ids.contains(&created.id.as_i64()) {
                                stored.synced_indexer_ids.push(created.id.as_i64());
                            }
                        }
                        Err(e) => summary
                            .warnings
                            .push(format!("Failed creating '{}': {e}", remote.name)),
                    }
                }
            }
        }

        if do_clients {
            let existing = self.list_download_clients().await?;
            for remote in snapshot.download_clients {
                if !matches_prowlarr_tag_filter(&filter_tags, &remote.prowlarr_remote_labels) {
                    continue;
                }
                let matched = existing
                    .iter()
                    .find(|e| e.name.eq_ignore_ascii_case(&remote.name));
                let secret = if remote.secret_was_masked {
                    None
                } else {
                    remote.secret.map(|s| s.expose_secret().to_string())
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
                    options: matched
                        .map(|m| m.options.clone())
                        .unwrap_or_default(),
                    tag_ids: matched.map(|m| m.tag_ids.clone()).unwrap_or_default(),
                };
                if let Some(m) = matched {
                    match self.update_download_client(m.id, input).await {
                        Ok(updated) => {
                            summary.download_clients_updated += 1;
                            if !stored
                                .synced_download_client_ids
                                .contains(&updated.id.as_i64())
                            {
                                stored.synced_download_client_ids.push(updated.id.as_i64());
                            }
                        }
                        Err(e) => summary
                            .warnings
                            .push(format!("Failed updating client '{}': {e}", remote.name)),
                    }
                } else {
                    match self.create_download_client(input).await {
                        Ok(created) => {
                            summary.download_clients_created += 1;
                            if !stored
                                .synced_download_client_ids
                                .contains(&created.id.as_i64())
                            {
                                stored.synced_download_client_ids.push(created.id.as_i64());
                            }
                        }
                        Err(e) => summary
                            .warnings
                            .push(format!("Failed creating client '{}': {e}", remote.name)),
                    }
                }
            }
        }

        stored.last_synced_at = Some(Utc::now());
        if let Err(err) = self
            .config_store
            .set_json(KEY_PROWLARR_CONFIG, &stored, 1)
            .await
        {
            tracing::warn!(error = %err, "Failed to persist Prowlarr sync metadata");
        }

        Ok(summary)
    }
}
