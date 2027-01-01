//! Stateless Metadata Relay mobile push forwarding client (`/push/v1/*`).
//!
//! Owns [`PushRelayClient`], [`RelaySendPayload`], and [`PushRelayStatusResponse`] matching
//! `docs/MOBILE_PUSH_RELAY_SPEC.md`. Does *not* own RFC 8291 encryption (`mobile_push::crypto`)
//! or UnifiedPush delivery (`mobile_push::unified_push`).
//! Invariants: uses an isolated `HttpResilience` breaker key (`push_relay:<origin>`) so push
//! outages never trip metadata/OAuth circuit breakers; caps request bodies at 6144 bytes; never
//! sends an `Origin` header; scrubs device tokens and bearer tokens from every error string.

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::http::{
    HttpClientFactory, read_limited_text, reject_cloud_metadata_url, reject_url_credentials,
};
use crate::resilience::{ClassifiedHttpError, HttpResilience, parse_retry_after};

use super::{LiveActivityContentState, MobilePushError, PushDeliveryOutcome, scrub_push_secrets};

pub const MAX_RELAY_BODY_BYTES: usize = 6144;
const MAX_RELAY_ERROR_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApnsEnvironment {
    Production,
    Sandbox,
}

impl ApnsEnvironment {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Production => "production",
            Self::Sandbox => "sandbox",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushPriority {
    High,
    Normal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApnsLiveActivityEvent {
    Update,
    End,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushRelayProvidersStatus {
    #[serde(default)]
    pub apns: bool,
    #[serde(default)]
    pub apns_live_activity: bool,
    #[serde(default)]
    pub fcm: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushRelayStatusResponse {
    pub enabled: bool,
    pub version: u32,
    pub providers: PushRelayProvidersStatus,
    pub max_payload_bytes: usize,
    #[serde(default)]
    pub supported_encodings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ApnsAlertRelayRequest {
    pub environment: ApnsEnvironment,
    pub device_token: String,
    pub encoding: &'static str,
    pub payload_b64: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<PushPriority>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collapse_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ApnsLiveActivityRelayRequest {
    pub environment: ApnsEnvironment,
    pub device_token: String,
    pub event: ApnsLiveActivityEvent,
    pub timestamp: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dismissal_date: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<PushPriority>,
    pub content_state: LiveActivityContentState,
}

#[derive(Debug, Clone, Serialize)]
pub struct FcmDataRelayRequest {
    pub device_token: String,
    pub encoding: &'static str,
    pub payload_b64: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<PushPriority>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collapse_key: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "provider", rename_all = "snake_case")]
pub enum RelaySendPayload {
    Apns(ApnsAlertRelayRequest),
    ApnsLiveActivity(ApnsLiveActivityRelayRequest),
    Fcm(FcmDataRelayRequest),
}

impl RelaySendPayload {
    fn device_token(&self) -> &str {
        match self {
            Self::Apns(r) => &r.device_token,
            Self::ApnsLiveActivity(r) => &r.device_token,
            Self::Fcm(r) => &r.device_token,
        }
    }
}

#[derive(Debug, Deserialize)]
struct RelayErrorBody {
    #[serde(default)]
    error: String,
    #[serde(default)]
    message: String,
}

#[derive(Clone)]
pub struct PushRelayClient {
    http: HttpClientFactory,
    resilience: HttpResilience,
    base_url: String,
    bearer_token: Option<SecretString>,
    instance_id: String,
}

impl std::fmt::Debug for PushRelayClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushRelayClient")
            .field("base_url", &self.base_url)
            .field(
                "bearer_token",
                &self.bearer_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("instance_id", &self.instance_id)
            .finish()
    }
}

impl PushRelayClient {
    pub fn new(
        http: HttpClientFactory,
        resilience: HttpResilience,
        base_url: impl Into<String>,
        bearer_token: Option<SecretString>,
        instance_id: impl Into<String>,
    ) -> Self {
        Self {
            http,
            resilience,
            base_url: base_url.into().trim().trim_end_matches('/').to_string(),
            bearer_token,
            instance_id: instance_id.into(),
        }
    }

    fn normalized_origin_and_url(&self, path: &str) -> Result<(String, String), MobilePushError> {
        reject_cloud_metadata_url(&self.base_url)
            .map_err(|e| MobilePushError::Ssrf(e.to_string()))?;
        let parsed = Url::parse(&self.base_url)
            .map_err(|_| MobilePushError::Validation("Invalid push relay base URL".to_string()))?;
        reject_url_credentials(&parsed).map_err(|e| MobilePushError::Ssrf(e.to_string()))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(MobilePushError::Validation(
                "Push relay URL must use http:// or https://".to_string(),
            ));
        }
        let origin = parsed.origin().ascii_serialization();
        let full = format!("{}{}", self.base_url, path);
        Ok((origin, full))
    }

    pub async fn status(&self) -> Result<PushRelayStatusResponse, MobilePushError> {
        let (origin, url) = self.normalized_origin_and_url("/push/v1/status")?;
        let origin_key = format!("push_relay:{origin}");
        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await
            .map_err(|e| {
                MobilePushError::Http(ClassifiedHttpError::transient(e.to_string(), None))
            })?;

        let res = match client.get(&url).send().await {
            Ok(res) => res,
            Err(e) => {
                self.resilience.record_circuit_failure(&origin_key).await;
                return Err(MobilePushError::Http(ClassifiedHttpError::transient(
                    format!("Push relay status request failed: {}", e.without_url()),
                    None,
                )));
            }
        };
        let status = res.status();
        if !status.is_success() {
            return Err(MobilePushError::Http(
                ClassifiedHttpError::from_status_and_retry(
                    status,
                    parse_retry_after(res.headers()),
                    format!("Push relay status returned HTTP {}", status.as_u16()),
                ),
            ));
        }
        let body = read_limited_text(res, MAX_RELAY_ERROR_BYTES)
            .await
            .map_err(|e| {
                MobilePushError::Http(ClassifiedHttpError::transient(e.to_string(), None))
            })?;
        serde_json::from_str(&body).map_err(|e| {
            MobilePushError::Validation(format!("Invalid push relay status JSON: {e}"))
        })
    }

    pub async fn send(
        &self,
        payload: &RelaySendPayload,
    ) -> Result<PushDeliveryOutcome, MobilePushError> {
        if let RelaySendPayload::ApnsLiveActivity(ref la) = *payload {
            la.content_state.validate()?;
        }
        let body_bytes = serde_json::to_vec(payload)
            .map_err(|e| MobilePushError::Validation(format!("Invalid relay payload: {e}")))?;
        if body_bytes.len() > MAX_RELAY_BODY_BYTES {
            return Err(MobilePushError::Validation(format!(
                "Push relay body exceeds {MAX_RELAY_BODY_BYTES} bytes"
            )));
        }

        let (origin, url) = self.normalized_origin_and_url("/push/v1/send")?;
        let origin_key = format!("push_relay:{origin}");
        self.resilience
            .check_circuit(&origin_key)
            .await
            .map_err(|e| {
                MobilePushError::Http(ClassifiedHttpError::transient(e.to_string(), None))
            })?;

        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await
            .map_err(|e| {
                MobilePushError::Http(ClassifiedHttpError::transient(e.to_string(), None))
            })?;

        let mut req = client
            .post(&url)
            .header(CONTENT_TYPE, "application/json")
            .header("X-Marquee-Instance-Id", &self.instance_id)
            .body(body_bytes);

        let token_secret = self
            .bearer_token
            .as_ref()
            .map(|s| s.expose_secret().trim())
            .filter(|s| !s.is_empty());
        if let Some(tok) = token_secret {
            req = req.header(AUTHORIZATION, format!("Bearer {tok}"));
        }

        let device_tok = payload.device_token();
        let secrets: Vec<&str> = match token_secret {
            Some(tok) => vec![tok, device_tok],
            None => vec![device_tok],
        };

        let res = match req.send().await {
            Ok(res) => res,
            Err(e) => {
                self.resilience.record_circuit_failure(&origin_key).await;
                let safe = scrub_push_secrets(&e.without_url().to_string(), &secrets);
                return Err(MobilePushError::Http(ClassifiedHttpError::transient(
                    format!("Push relay transport failed: {safe}"),
                    None,
                )));
            }
        };

        let status = res.status();
        if status.is_success() {
            self.resilience.record_circuit_success(&origin_key).await;
            return Ok(PushDeliveryOutcome::Delivered);
        }

        let retry_after = parse_retry_after(res.headers());
        let raw_body = read_limited_text(res, MAX_RELAY_ERROR_BYTES)
            .await
            .unwrap_or_default();
        let parsed_err = serde_json::from_str::<RelayErrorBody>(&raw_body).ok();
        let err_code = parsed_err
            .as_ref()
            .map(|b| b.error.as_str())
            .unwrap_or("");

        // Per docs/MOBILE_PUSH_RELAY_SPEC.md §2.2, the relay normalizes unregistered APNs/FCM
        // tokens strictly to HTTP 410 (`token_unregistered`). Never treat a bare 404 (wrong URL
        // or pre-deploy route) as permission to wipe registered user devices.
        if status.as_u16() == 410 || err_code == "token_unregistered" {
            self.resilience.record_circuit_success(&origin_key).await;
            let reason = parsed_err
                .map(|b| b.message)
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| "Device token is no longer active".to_string());
            return Ok(PushDeliveryOutcome::Unregistered {
                reason: scrub_push_secrets(&reason, &secrets),
            });
        }

        let detail = parsed_err
            .as_ref()
            .map(|b| b.message.as_str())
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| raw_body.trim());
        let safe_detail: String = scrub_push_secrets(detail, &secrets)
            .chars()
            .take(180)
            .collect();
        let msg = if safe_detail.is_empty() {
            format!("Push relay returned HTTP {}", status.as_u16())
        } else {
            format!("Push relay returned HTTP {}: {safe_detail}", status.as_u16())
        };

        // Per MOBILE_PUSH_RELAY_SPEC §2.2, 503 provider_not_configured is permanent.
        let http_err = if status.as_u16() == 503 && err_code == "provider_not_configured" {
            ClassifiedHttpError {
                message: msg,
                status: Some(503),
                permanent: true,
                retry_after: None,
            }
        } else {
            ClassifiedHttpError::from_status_and_retry(status, retry_after, msg)
        };
        if !http_err.permanent {
            self.resilience.record_circuit_failure(&origin_key).await;
        }
        Err(MobilePushError::Http(http_err))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn relay_send_wire_shapes_and_error_classification() {
        let srv = MockServer::start().await;
        let client = PushRelayClient::new(
            HttpClientFactory::new_default(),
            HttpResilience::new(),
            srv.uri(),
            Some(SecretString::from("relay-secret-xyz".to_string())),
            "inst-123",
        );

        let apns_req = RelaySendPayload::Apns(ApnsAlertRelayRequest {
            environment: ApnsEnvironment::Production,
            device_token: "a".repeat(64),
            encoding: "aes128gcm",
            payload_b64: "AAAA".to_string(),
            ttl_secs: Some(3600),
            priority: Some(PushPriority::High),
            collapse_id: None,
            thread_id: Some("requests".to_string()),
        });
        Mock::given(method("POST"))
            .and(path("/push/v1/send"))
            .and(header("authorization", "Bearer relay-secret-xyz"))
            .and(header("x-marquee-instance-id", "inst-123"))
            .and(body_json(serde_json::json!({
                "provider": "apns",
                "environment": "production",
                "device_token": "a".repeat(64),
                "encoding": "aes128gcm",
                "payload_b64": "AAAA",
                "ttl_secs": 3600,
                "priority": "high",
                "thread_id": "requests",
            })))
            .respond_with(ResponseTemplate::new(202).set_body_json(serde_json::json!({
                "ok": true, "provider": "apns"
            })))
            .mount(&srv)
            .await;
        assert_eq!(client.send(&apns_req).await.unwrap(), PushDeliveryOutcome::Delivered);

        // Live activity rejects unknown fields on deserialize.
        let bad_la = serde_json::from_value::<LiveActivityContentState>(serde_json::json!({
            "stage": "downloading",
            "progress_pct": 50,
            "title": "Dune"
        }));
        assert!(bad_la.is_err());

        // 410 token_unregistered -> Unregistered
        let srv410 = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/push/v1/send"))
            .respond_with(ResponseTemplate::new(410).set_body_json(serde_json::json!({
                "ok": false,
                "error": "token_unregistered",
                "message": "Gone"
            })))
            .mount(&srv410)
            .await;
        let c410 = PushRelayClient::new(
            HttpClientFactory::new_default(),
            HttpResilience::new(),
            srv410.uri(),
            None,
            "inst-123",
        );
        let fcm = RelaySendPayload::Fcm(FcmDataRelayRequest {
            device_token: "b".repeat(80),
            encoding: "aes128gcm",
            payload_b64: "BBBB".to_string(),
            ttl_secs: Some(3600),
            priority: Some(PushPriority::Normal),
            collapse_key: None,
        });
        assert!(matches!(
            c410.send(&fcm).await.unwrap(),
            PushDeliveryOutcome::Unregistered { .. }
        ));

        // Bare 404 (wrong URL or pre-deploy route) must NOT return Unregistered.
        let srv404 = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/push/v1/send"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&srv404)
            .await;
        let c404 = PushRelayClient::new(
            HttpClientFactory::new_default(),
            HttpResilience::new(),
            srv404.uri(),
            None,
            "inst-123",
        );
        let err404 = c404.send(&fcm).await.unwrap_err();
        assert!(err404.is_permanent(), "bare 404 must be permanent HTTP error, not Unregistered");

        // 503 provider_not_configured -> permanent
        let srv503 = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/push/v1/send"))
            .respond_with(ResponseTemplate::new(503).set_body_json(serde_json::json!({
                "ok": false,
                "error": "provider_not_configured",
                "message": "Missing secret relay-secret-xyz"
            })))
            .mount(&srv503)
            .await;
        let c503 = PushRelayClient::new(
            HttpClientFactory::new_default(),
            HttpResilience::new(),
            srv503.uri(),
            Some(SecretString::from("relay-secret-xyz".to_string())),
            "inst-123",
        );
        let err503 = c503.send(&fcm).await.unwrap_err();
        assert!(err503.is_permanent());
        assert!(!err503.to_string().contains("relay-secret-xyz"));
    }
}
