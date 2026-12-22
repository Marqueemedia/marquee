//! Trakt v2 OAuth 2.0 Device Code authorization, token refresh, and revocation.
//!
//! Owns `start_device_auth`, `poll_device_token`, `refresh_access_token`, and `revoke_token`.
//! Does *not* own chart/list/watchlist feed endpoints (`trakt::feeds`) or DTO definitions (`trakt::dto`).
//! Invariant: `refresh_access_token` paces via rate-limit only (never auto-retried on 5xx/transport)
//! because Trakt rotates and invalidates single-use `refresh_token` values on first processing.

use anyhow::{Context, Result};
use reqwest::StatusCode;
use secrecy::ExposeSecret;

use super::dto::{RawDeviceCode, RawOAuthToken, TraktApiError, TraktApiErrorKind, TraktDeviceCode, TraktDevicePollResult, TraktOAuthToken};
use super::{TraktClient, classify_trakt_status};
use crate::http::{SMALL_MAX_RESPONSE_BYTES, read_limited_bytes, redact_secrets_in_text};
use crate::metadata::send_with_resilience;

impl TraktClient {

    /// Starts Trakt OAuth 2.0 Device Code authorization (`POST /oauth/device/code`).
    pub async fn start_device_auth(&self) -> Result<TraktDeviceCode> {
        let url = self.build_url("/oauth/device/code")?;
        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await?;
        let payload = serde_json::json!({
            "client_id": self.client_id.expose_secret().trim(),
        });
        let res = send_with_resilience(&self.resilience, "trakt", || {
            self.apply_headers(client.post(url.clone()).json(&payload), None)
        })
        .await
        .map_err(|e| {
            anyhow::anyhow!(
                "Trakt device auth start failed: {}",
                redact_secrets_in_text(&e.to_string())
            )
        })?;
        let status = res.status();
        if !status.is_success() {
            let snippet = read_limited_bytes(res, 2048)
                .await
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_default();
            return Err(classify_trakt_status(status, &snippet));
        }
        let bytes = read_limited_bytes(res, SMALL_MAX_RESPONSE_BYTES).await?;
        let raw: RawDeviceCode =
            serde_json::from_slice(&bytes).context("Failed parsing Trakt device code response")?;
        Ok(TraktDeviceCode {
            device_code: raw.device_code,
            user_code: raw.user_code,
            verification_url: raw.verification_url,
            expires_in: raw.expires_in.clamp(60, 3600),
            interval: raw.interval.clamp(2, 30),
        })
    }

    /// Polls `POST /oauth/device/token` once for an issued device code.
    /// Does not retry 4xx polling responses (`400` pending, `409` used, `410` expired, `418` denied).
    pub async fn poll_device_token(&self, device_code: &str) -> Result<TraktDevicePollResult> {
        let secret = self.require_client_secret()?;
        let url = self.build_url("/oauth/device/token")?;
        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await?;
        let payload = serde_json::json!({
            "code": device_code.trim(),
            "client_id": self.client_id.expose_secret().trim(),
            "client_secret": secret,
        });
        let res = self
            .apply_headers(client.post(url).json(&payload), None)
            .send()
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "Trakt device token poll failed: {}",
                    redact_secrets_in_text(&e.without_url().to_string())
                )
            })?;
        match res.status() {
            StatusCode::OK => {
                let bytes = read_limited_bytes(res, SMALL_MAX_RESPONSE_BYTES).await?;
                let raw: RawOAuthToken = serde_json::from_slice(&bytes)
                    .context("Failed parsing Trakt OAuth token response")?;
                Ok(TraktDevicePollResult::Authorized(raw.into_token()))
            }
            StatusCode::BAD_REQUEST => Ok(TraktDevicePollResult::Pending),
            StatusCode::NOT_FOUND => Ok(TraktDevicePollResult::NotFound),
            StatusCode::CONFLICT => Ok(TraktDevicePollResult::AlreadyUsed),
            StatusCode::GONE => Ok(TraktDevicePollResult::Expired),
            status if status.as_u16() == 418 => Ok(TraktDevicePollResult::Denied),
            StatusCode::TOO_MANY_REQUESTS => Ok(TraktDevicePollResult::SlowDown),
            status => {
                let snippet = read_limited_bytes(res, 2048)
                    .await
                    .ok()
                    .and_then(|b| String::from_utf8(b).ok())
                    .unwrap_or_default();
                Err(classify_trakt_status(status, &snippet))
            }
        }
    }

    /// Refreshes an expired/expiring Trakt OAuth token (`POST /oauth/token`).
    /// Trakt rotates `refresh_token` on every refresh; callers must persist the returned bundle.
    pub async fn refresh_access_token(&self, refresh_token: &str) -> Result<TraktOAuthToken> {
        let secret = self.require_client_secret()?;
        let url = self.build_url("/oauth/token")?;
        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await?;
        let payload = serde_json::json!({
            "refresh_token": refresh_token.trim(),
            "client_id": self.client_id.expose_secret().trim(),
            "client_secret": secret,
            "redirect_uri": "urn:ietf:wg:oauth:2.0:oob",
            "grant_type": "refresh_token",
        });
        // Trakt rotates and invalidates `refresh_token` on first processing, so we pace
        // proactively without auto-retrying transport/5xx errors that could replay a spent token.
        self.resilience.acquire_rate_limit("metadata:trakt", 2).await;
        let res = self
            .apply_headers(client.post(url).json(&payload), None)
            .send()
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "Trakt token refresh failed: {}",
                    redact_secrets_in_text(&e.without_url().to_string())
                )
            })?;
        let status = res.status();
        if !status.is_success() {
            let snippet = read_limited_bytes(res, 2048)
                .await
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_default();
            if status == StatusCode::BAD_REQUEST || status == StatusCode::UNAUTHORIZED {
                return Err(TraktApiError {
                    kind: TraktApiErrorKind::Unauthorized,
                    message: "Trakt OAuth refresh token was rejected or revoked (reconnect Trakt)"
                        .to_string(),
                }
                .into());
            }
            return Err(classify_trakt_status(status, &snippet));
        }
        let bytes = read_limited_bytes(res, SMALL_MAX_RESPONSE_BYTES).await?;
        let raw: RawOAuthToken = serde_json::from_slice(&bytes)
            .context("Failed parsing Trakt refreshed OAuth token")?;
        Ok(raw.into_token())
    }

    /// Best-effort revocation of a Trakt OAuth token on disconnect (`POST /oauth/revoke`).
    pub async fn revoke_token(&self, access_token: &str) -> Result<()> {
        let Some(secret) = self
            .client_secret
            .as_ref()
            .map(|s| s.expose_secret().trim())
            .filter(|s| !s.is_empty())
        else {
            return Ok(());
        };
        let url = self.build_url("/oauth/revoke")?;
        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await?;
        let payload = serde_json::json!({
            "token": access_token.trim(),
            "client_id": self.client_id.expose_secret().trim(),
            "client_secret": secret,
        });
        let _ = self
            .apply_headers(client.post(url).json(&payload), None)
            .send()
            .await;
        Ok(())
    }

}
