//! Mobile companion push delivery transports and RFC 8291 end-to-end encryption.
//!
//! Owns [`PushEnvelope`], [`LiveActivityStage`], [`LiveActivityContentState`],
//! [`PushDeliveryOutcome`], [`MobilePushError`], [`validate_mobile_deep_link`], and submodules
//! `crypto` (RFC 8291 `aes128gcm`), `unified_push` (direct Android distributor delivery with SSRF
//! guard), and `relay` (stateless Metadata Relay `/push/v1/*` client).
//! Does *not* own DB persistence, AEAD secret storage, or outbox scheduling (`marquee-core`).
//! Invariants: 100% pure-Rust `rustls` (zero OpenSSL); Live Activity payloads strictly deny
//! unknown fields; deep links accept only bounded `marquee://` URIs without control chars.

pub mod crypto;
pub mod relay;
pub mod unified_push;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;

use crate::resilience::ClassifiedHttpError;

pub use crypto::{
    MAX_PUSH_CIPHERTEXT_BYTES, MAX_PUSH_PLAINTEXT_BYTES, encrypt_web_push, validate_auth_secret,
    validate_p256dh_public_key,
};
pub use relay::{
    ApnsAlertRelayRequest, ApnsEnvironment, ApnsLiveActivityEvent, ApnsLiveActivityRelayRequest,
    FcmDataRelayRequest, MAX_RELAY_BODY_BYTES, PushPriority, PushRelayClient,
    PushRelayProvidersStatus, PushRelayStatusResponse, RelaySendPayload,
};
pub use unified_push::{
    UnifiedPushClient, normalize_allowed_origin, validate_unified_push_endpoint,
    validate_unified_push_endpoint_live,
};

pub const MAX_DEEP_LINK_LEN: usize = 255;

#[derive(Debug, Error)]
pub enum MobilePushError {
    #[error("{0}")]
    Validation(String),
    #[error("Push encryption error: {0}")]
    Crypto(String),
    #[error("Push endpoint blocked by SSRF policy: {0}")]
    Ssrf(String),
    #[error("{0}")]
    Http(#[from] ClassifiedHttpError),
}

impl MobilePushError {
    pub fn is_permanent(&self) -> bool {
        match self {
            Self::Validation(_) | Self::Crypto(_) | Self::Ssrf(_) => true,
            Self::Http(err) => err.permanent,
        }
    }
}

/// Result of attempting a single push delivery to UnifiedPush or the Metadata Relay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushDeliveryOutcome {
    Delivered,
    /// Upstream reported `404`/`410` or `token_unregistered` — caller should delete the device/activity row.
    Unregistered {
        reason: String,
    },
}

/// End-to-end encrypted mobile notification plaintext envelope (<= 2048 UTF-8 bytes before encryption).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PushEnvelope {
    pub v: u8,
    pub id: i64,
    pub category: String,
    pub title: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deep_link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_item_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_target_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artwork_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<LiveActivityStage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eta_secs: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveActivityStage {
    Queued,
    Downloading,
    Importing,
    Available,
    Failed,
}

impl LiveActivityStage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Downloading => "downloading",
            Self::Importing => "importing",
            Self::Available => "available",
            Self::Failed => "failed",
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Available | Self::Failed)
    }
}

/// Strictly sanitized numeric/enum state for unencrypted APNs Live Activity pushes.
/// `deny_unknown_fields` guarantees titles, usernames, or URLs can never be smuggled in plaintext.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveActivityContentState {
    pub stage: LiveActivityStage,
    pub progress_pct: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eta_secs: Option<u32>,
}

impl LiveActivityContentState {
    pub fn validate(&self) -> Result<(), MobilePushError> {
        if self.progress_pct > 100 {
            return Err(MobilePushError::Validation(
                "progress_pct must be between 0 and 100".to_string(),
            ));
        }
        if let Some(eta) = self.eta_secs
            && eta > 86_400
        {
            return Err(MobilePushError::Validation(
                "eta_secs must be between 0 and 86400".to_string(),
            ));
        }
        Ok(())
    }
}

/// Scrubs explicit literal secrets (endpoint URLs, device tokens, bearer tokens) and generic
/// URL/text secrets from outbound push error strings.
pub(crate) fn scrub_push_secrets(raw: &str, secrets: &[&str]) -> String {
    let mut out = raw.to_string();
    for secret in secrets {
        let s = secret.trim();
        if !s.is_empty() {
            out = out.replace(s, "[REDACTED]");
        }
    }
    crate::http::redact_secrets_in_text(&out)
}

/// Validates that a mobile deep link strictly uses the `marquee://` scheme with no control
/// characters or whitespace and stays within DB column bounds (`<= 255` chars).
pub fn validate_mobile_deep_link(raw: &str) -> Result<(), MobilePushError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_DEEP_LINK_LEN
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(MobilePushError::Validation(
            "Invalid mobile deep link".to_string(),
        ));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|_| MobilePushError::Validation("Malformed mobile deep link".to_string()))?;
    if !parsed.scheme().eq_ignore_ascii_case("marquee")
        || parsed.host_str().is_none_or(str::is_empty)
    {
        return Err(MobilePushError::Validation(
            "Mobile deep link must use marquee:// scheme with a target host".to_string(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::validate_mobile_deep_link;

    #[test]
    fn mobile_deep_link_allows_activity_and_media_paths() {
        assert!(validate_mobile_deep_link("marquee://activity").is_ok());
        assert!(validate_mobile_deep_link("marquee://media/42").is_ok());
        assert!(validate_mobile_deep_link("https://evil.example.com/activity").is_err());
    }
}
