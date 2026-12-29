//! Media server DTOs, encrypted-token decryption, error classification, and validation helpers.
//!
//! Owns `MediaServerView`, `SaveMediaServerInput`, `MediaServerRefreshOutcome`,
//! `DetailedRefreshOutcome`, `decrypt_media_server_token`, `classify_delivery_error`,
//! `normalize_machine_id`, and `validate_path_mappings`. Does *not* own service CRUD
//! (`media_servers::mod`) or outbox refresh dispatch (`media_servers::refresh`).
//! Invariants: `Debug` impls redact plaintext tokens; path mappings reject traversal and control chars.

use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};
use marquee_domain::{MediaServerId, MediaServerType, TagId};
use marquee_integrations::http::{is_ssrf_blocked_error, redact_url_secrets};
use marquee_integrations::media_servers::PathMapping;
use marquee_integrations::resilience::ClassifiedHttpError;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};

use crate::error::CoreError;

pub(crate) const MEDIA_SERVER_TOKEN_AAD: &[u8] = b"marquee:media_server:token";
const MAX_PATH_MAPPINGS: usize = 64;

pub(crate) fn media_server_row_aad(id: i64) -> Vec<u8> {
    format!("media_servers:{id}:api_token").into_bytes()
}

pub(super) fn decrypt_media_server_token(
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

/// Decrypted read-only connection details for an existing media server row, exposed to
/// Core federation services (e.g. Jellyfin user directory discovery) so they never query
/// `media_servers` or decrypt its API tokens directly.
#[derive(Clone)]
pub(crate) struct MediaServerConnectionInfo {
    pub id: MediaServerId,
    pub name: String,
    pub server_type: MediaServerType,
    pub base_url: String,
    pub allow_insecure_tls: bool,
    pub api_token: SecretString,
}

impl std::fmt::Debug for MediaServerConnectionInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaServerConnectionInfo")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("server_type", &self.server_type)
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .field("api_token", &"[REDACTED]")
            .finish()
    }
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
    #[serde(default)]
    pub tag_ids: Vec<TagId>,
    pub path_mappings: Vec<PathMapping>,
    pub server_name: Option<String>,
    pub server_version: Option<String>,
    pub machine_id: Option<String>,
    pub last_status: Option<String>,
    pub last_error: Option<String>,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Deserialize)]
pub struct SaveMediaServerInput {
    pub name: String,
    pub server_type: MediaServerType,
    pub base_url: String,
    /// Secret token; `None` preserves existing token on update, `Some("")` clears it.
    pub api_token: Option<SecretString>,
    /// Optional Plex PIN discovery session token (resolved server-side via `PlexDiscoveryStore`).
    pub plex_discovery_token: Option<SecretString>,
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
    pub tag_ids: Vec<TagId>,
    #[serde(default)]
    pub path_mappings: Vec<PathMapping>,
}

impl std::fmt::Debug for SaveMediaServerInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaveMediaServerInput")
            .field("name", &self.name)
            .field("server_type", &self.server_type)
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("api_token", &self.api_token.as_ref().map(|_| "[REDACTED]"))
            .field(
                "plex_discovery_token",
                &self.plex_discovery_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("plex_machine_id", &self.plex_machine_id)
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .field("enabled", &self.enabled)
            .field("notify_on_import", &self.notify_on_import)
            .field("notify_on_upgrade", &self.notify_on_upgrade)
            .field("notify_on_rename", &self.notify_on_rename)
            .field("notify_on_delete", &self.notify_on_delete)
            .field("path_mappings", &self.path_mappings)
            .finish()
    }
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

#[derive(Debug, Clone)]
pub(super) struct DetailedRefreshOutcome {
    pub(super) outcome: MediaServerRefreshOutcome,
    pub(super) persist_status: bool,
    pub(super) permanent: bool,
    pub(super) retry_after: Option<StdDuration>,
}

pub(super) fn classify_delivery_error(err: &anyhow::Error) -> (bool, Option<StdDuration>) {
    if let Some(http_err) = err.downcast_ref::<ClassifiedHttpError>() {
        return (http_err.permanent, http_err.retry_after);
    }
    if is_ssrf_blocked_error(err.as_ref()) {
        return (true, None);
    }
    (false, None)
}


pub(super) fn normalize_machine_id(raw: Option<&str>) -> Result<Option<String>, CoreError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if trimmed.chars().count() > 128 || trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "machine_id must be 1..128 non-control characters",
            Some("plex_machine_id"),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

pub(super) fn validate_path_mappings(mappings: &[PathMapping]) -> Result<(), CoreError> {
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

