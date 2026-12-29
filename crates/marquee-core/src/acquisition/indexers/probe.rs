//! Live indexer connection testing, adapter construction, and single-flight `<caps>` caching.
//!
//! Owns `test_indexer`, `test_indexer_config`, `resolve_indexer_caps`, and `build_indexer_adapter`
//! on `AcquisitionService`. Does *not* own indexer CRUD (`indexers::mod`) or telemetry writes
//! (`indexers::health`).
//! Invariants: never holds DB write transactions across HTTP calls; never poisons the live
//! `<caps>` cache from unsaved `test_indexer_config` probes; keys cache by `(id, updated_at_micros)`
//! with single-flight `get_with`; enforces `ensure_indexer_secret_reuse_allowed` on saved-secret tests.

use std::time::Instant;

use marquee_db::entities::indexers;
use marquee_domain::{IndexerId, IndexerProtocol};
use marquee_integrations::http::{
    configured_env_proxy_url, redact_additional_params, redact_secrets_in_text, redact_url_secrets,
    same_url_origin,
};
use marquee_integrations::indexers::{
    HttpIndexerClient, IndexerCapabilities, IndexerClient, IndexerConfig,
};
use sea_orm::EntityTrait;
use secrecy::{ExposeSecret, SecretString};

use crate::error::CoreError;

use super::super::validation::{
    MAX_GENERAL_API_SECRET_BYTES, classify_indexer_error, redact_display_url,
    validate_additional_params, validate_api_path, validate_indexer_url,
    validate_optional_api_secret,
};
use super::super::{
    AcquisitionService, aad_indexer, aad_indexer_additional_params, aad_indexer_base_url,
};
use super::crypto::{
    decrypt_optional_prefixed, decrypt_prefixed, ensure_indexer_secret_reuse_allowed,
};

pub(crate) fn caps_cache_key(row: &indexers::Model) -> (i64, i64) {
    (row.id, row.updated_at.timestamp_micros())
}

impl AcquisitionService {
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
                    .insert(caps_cache_key(&row), Some(caps.clone()))
                    .await;
                self.record_indexer_outcome(row.id, true, latency_ms, None, None, false)
                    .await;
                Ok(caps)
            }
            Err(err) => {
                let redacted = redact_secrets_in_text(&err.to_string());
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
    /// Does not write to the live `<caps>` cache so unsaved edits never poison active searches.
    #[allow(clippy::too_many_arguments)]
    pub async fn test_indexer_config(
        &self,
        existing_id: Option<IndexerId>,
        protocol: IndexerProtocol,
        base_url: &str,
        api_path: Option<String>,
        api_key: Option<SecretString>,
        allow_insecure_tls: bool,
        additional_params: Option<String>,
        use_proxy: Option<bool>,
    ) -> Result<IndexerCapabilities, CoreError> {
        let clean_url = validate_indexer_url(protocol, base_url)?;
        let clean_api_path = validate_api_path(api_path.as_deref())?;
        let clean_additional_params = validate_additional_params(additional_params.as_deref())?;
        let validated_key = validate_optional_api_secret(
            api_key.as_ref().map(|s| s.expose_secret()),
            "api_key",
            MAX_GENERAL_API_SECRET_BYTES,
        )?;

        let existing_row = if let Some(id) = existing_id {
            let row = indexers::Entity::find_by_id(id.as_i64())
                .one(self.db.read().conn())
                .await?
                .ok_or_else(|| {
                    CoreError::NotFound(format!("Indexer {} not found", id.as_i64()))
                })?;
            Some(row)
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

        let mut reused_base_url = false;
        let effective_url = match existing_decrypted.as_ref() {
            Some((existing_url, _))
                if same_url_origin(existing_url, &clean_url)
                    && (clean_url == redact_url_secrets(existing_url)
                        || clean_url == redact_display_url(existing_url)) =>
            {
                if existing_url != &clean_url {
                    reused_base_url = true;
                }
                existing_url.clone()
            }
            _ => clean_url,
        };
        if reused_base_url && let Some(ref row) = existing_row {
            let (existing_url, _) = existing_decrypted.as_ref().unwrap();
            ensure_indexer_secret_reuse_allowed(
                row,
                existing_url,
                protocol,
                &effective_url,
                &clean_api_path,
                allow_insecure_tls,
                "base_url",
                "Testing indexer",
            )?;
        }

        let effective_additional_params = match (
            clean_additional_params.as_deref(),
            existing_row.as_ref(),
            existing_decrypted.as_ref(),
        ) {
            (Some(submitted), Some(row), Some((existing_url, Some(existing_params))))
                if redact_additional_params(existing_params) == submitted =>
            {
                if existing_params != submitted {
                    ensure_indexer_secret_reuse_allowed(
                        row,
                        existing_url,
                        protocol,
                        &effective_url,
                        &clean_api_path,
                        allow_insecure_tls,
                        "additional_params",
                        "Testing indexer",
                    )?;
                }
                Some(existing_params.clone())
            }
            _ => clean_additional_params,
        };

        let resolved_key = match validated_key {
            Some(k) => Some(SecretString::from(k)),
            None => match (existing_row.as_ref(), existing_decrypted.as_ref()) {
                (Some(row), Some((existing_url, _))) => match row.api_key_enc.as_deref() {
                    Some(enc) => {
                        ensure_indexer_secret_reuse_allowed(
                            row,
                            existing_url,
                            protocol,
                            &effective_url,
                            &clean_api_path,
                            allow_insecure_tls,
                            "api_key",
                            "Testing indexer",
                        )?;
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
        client.capabilities().await.map_err(|err| {
            let redacted = redact_secrets_in_text(&err.to_string());
            CoreError::BadRequest(format!("Indexer capability test failed: {redacted}"))
        })
    }

    /// Lazily resolves cached `<caps>` for an indexer with single-flight coalescing (`get_with`),
    /// keyed by `(id, updated_at_micros)` so updates never suffer stale re-insertion races.
    /// Positive hits cache for 6h; transient failures cache `None` for 5m via custom `Expiry`.
    pub(crate) async fn resolve_indexer_caps(
        &self,
        idx_row: &indexers::Model,
        client: &HttpIndexerClient,
    ) -> Option<IndexerCapabilities> {
        if idx_row.protocol.eq_ignore_ascii_case("torrent_rss") {
            return None;
        }
        let key = caps_cache_key(idx_row);
        let client = client.clone();
        self.indexer_caps_cache
            .get_with(key, async move {
                match tokio::time::timeout(
                    std::time::Duration::from_secs(4),
                    client.capabilities(),
                )
                .await
                {
                    Ok(Ok(caps)) => Some(caps),
                    _ => None,
                }
            })
            .await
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
}
