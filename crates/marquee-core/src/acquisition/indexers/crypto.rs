//! Indexer encryption helpers, view projection, and anti-exfiltration credential reuse guard.
//!
//! Owns `ENC_PREFIX`, `encrypt_prefixed`, `decrypt_prefixed`, `decrypt_optional_prefixed`,
//! `ensure_indexer_secret_reuse_allowed`, and `indexer_model_to_view`.
//! Does *not* own DB transactions (`indexers::mod`), HTTP probing (`indexers::probe`), or
//! telemetry updates (`indexers::health`).
//! Invariant: blocks reusing stored `api_key`, `TorrentRss` passkey URL, or `additional_params`
//! across TLS downgrades (`allow_insecure_tls: false -> true`), protocol changes, or origin/path changes.

use marquee_db::entities::indexers;
use marquee_domain::{IndexerProtocol, TagId};
use marquee_integrations::http::same_url_origin;
use secrecy::ExposeSecret;

use crate::crypto::SecretKey;
use crate::error::CoreError;

use super::super::types::IndexerView;
use super::super::validation::model_to_indexer_view;
use super::super::{AcquisitionService, aad_indexer_additional_params, aad_indexer_base_url};

pub(super) const ENC_PREFIX: &str = "enc:";

pub(super) fn encrypt_prefixed(
    secret_key: &SecretKey,
    plaintext: &str,
    aad: &[u8],
) -> Result<String, CoreError> {
    Ok(format!(
        "{ENC_PREFIX}{}",
        secret_key.encrypt_with_aad(plaintext, aad)?
    ))
}

pub(super) fn decrypt_prefixed(
    secret_key: &SecretKey,
    stored: &str,
    aad: &[u8],
) -> Result<String, CoreError> {
    if let Some(ciphertext) = stored.strip_prefix(ENC_PREFIX) {
        Ok(secret_key
            .decrypt_with_aad(ciphertext, aad)?
            .expose_secret()
            .to_string())
    } else {
        Ok(stored.to_string())
    }
}

pub(super) fn decrypt_optional_prefixed(
    secret_key: &SecretKey,
    stored: Option<&str>,
    aad: &[u8],
) -> Result<Option<String>, CoreError> {
    stored
        .map(|s| decrypt_prefixed(secret_key, s, aad))
        .transpose()
}

fn normalized_url_path(raw: &str) -> Option<String> {
    url::Url::parse(raw.trim())
        .ok()
        .map(|u| u.path().trim_end_matches('/').to_string())
}

/// Prevents exfiltration or MITM downgrade when reusing stored indexer secrets (`api_key`,
/// redacted `TorrentRss` URL, or redacted `additional_params`).
#[allow(clippy::too_many_arguments)]
pub(super) fn ensure_indexer_secret_reuse_allowed(
    row: &indexers::Model,
    existing_base_url: &str,
    protocol: IndexerProtocol,
    effective_base_url: &str,
    api_path: &str,
    allow_insecure_tls: bool,
    field: &str,
    action_label: &str,
) -> Result<(), CoreError> {
    if row.protocol != protocol.as_str() {
        return Err(CoreError::validation(
            format!(
                "{action_label} with a different protocol requires providing a new {field} or clearing it explicitly"
            ),
            Some(field),
        ));
    }
    if allow_insecure_tls && !row.allow_insecure_tls {
        return Err(CoreError::validation(
            format!(
                "{action_label} while enabling allow_insecure_tls requires providing a new {field} or clearing it explicitly"
            ),
            Some(field),
        ));
    }
    if !same_url_origin(existing_base_url, effective_base_url)
        || normalized_url_path(existing_base_url) != normalized_url_path(effective_base_url)
    {
        return Err(CoreError::validation(
            format!(
                "{action_label} with a different base_url origin or path requires providing a new {field} or clearing it explicitly"
            ),
            Some(field),
        ));
    }
    let existing_api_path = row.api_path.trim().trim_end_matches('/');
    let next_api_path = api_path.trim().trim_end_matches('/');
    if existing_api_path != next_api_path {
        return Err(CoreError::validation(
            format!(
                "{action_label} with a different api_path requires providing a new {field} or clearing it explicitly"
            ),
            Some(field),
        ));
    }
    Ok(())
}

impl AcquisitionService {
    pub(super) fn indexer_model_to_view(
        &self,
        r: indexers::Model,
        tag_ids: Vec<TagId>,
    ) -> IndexerView {
        let dec_base_url = match decrypt_prefixed(
            &self.secret_key,
            &r.base_url,
            &aad_indexer_base_url(r.id),
        ) {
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
}
