//! Jellyfin and Emby credential-delegated external authentication.
//!
//! Owns `test_jellyfin_connection` and `jellyfin_login`, authenticating users against the
//! configured Jellyfin/Emby server via `/Users/AuthenticateByName` and scoping identities by
//! normalized server URL (`provider_issuer`).
//! Does *not* own MediaServer library refresh notifications (`marquee-integrations::media_servers`).
//! Invariants: rejects empty passwords; rejects remote accounts with `Policy.IsDisabled == true`;
//! sends standard `Authorization: MediaBrowser` header (compatible with Jellyfin 10.9+ and Emby).

use serde_json::{Value, json};

use marquee_integrations::http::{
    DEFAULT_MAX_RESPONSE_BYTES, read_limited_json, redact_urls_in_text, validate_base_url,
};

use crate::auth::{AuditContext, AuthPrincipal};
use crate::error::CoreError;

use super::identity::{IdentityResolutionInput, ResolvedRoles};
use super::{
    ExternalAuthService, JellyfinConnectionTestResult, non_empty_trimmed, normalize_provider_issuer,
};

impl ExternalAuthService {
    pub async fn test_jellyfin_connection(
        &self,
        server_url: &str,
        allow_insecure_tls: bool,
    ) -> Result<JellyfinConnectionTestResult, CoreError> {
        let base = server_url.trim().trim_end_matches('/');
        if base.is_empty() {
            return Err(CoreError::validation(
                "Jellyfin/Emby server_url is required",
                Some("server_url"),
            ));
        }
        let validated = validate_base_url(base, "")
            .map_err(|e| CoreError::validation(e.to_string(), Some("server_url")))?;
        let info_url = format!("{validated}/System/Info/Public");

        let client = self
            .http
            .get_or_build_no_redirects(allow_insecure_tls, None)
            .await
            .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;

        let res = client
            .get(&info_url)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| {
                CoreError::External(format!(
                    "Jellyfin/Emby connection failed: {}",
                    e.without_url()
                ))
            })?;
        if !res.status().is_success() {
            return Err(CoreError::External(format!(
                "Jellyfin/Emby server returned HTTP {}",
                res.status()
            )));
        }
        let body: Value = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| CoreError::External(format!("Invalid Jellyfin/Emby response: {e}")))?;
        let server_name = non_empty_trimmed(body.get("ServerName").and_then(Value::as_str))
            .unwrap_or("Media Server")
            .to_string();
        let version = non_empty_trimmed(body.get("Version").and_then(Value::as_str))
            .unwrap_or("unknown")
            .to_string();
        Ok(JellyfinConnectionTestResult {
            server_name,
            version,
        })
    }

    pub async fn jellyfin_login(
        &self,
        username: &str,
        password: &str,
        audit: AuditContext,
    ) -> Result<(AuthPrincipal, String), CoreError> {
        self.jellyfin_login_with_prev(username, password, audit, None)
            .await
    }

    pub async fn jellyfin_login_with_prev(
        &self,
        username: &str,
        password: &str,
        audit: AuditContext,
        previous_session_token: Option<&str>,
    ) -> Result<(AuthPrincipal, String), CoreError> {
        let cfg = self.settings.get_auth().await?.settings;
        let label = if cfg.jellyfin.server_type.eq_ignore_ascii_case("emby") {
            "Emby"
        } else {
            "Jellyfin"
        };
        if !cfg.jellyfin.enabled {
            return Err(CoreError::Forbidden(format!(
                "{label} authentication is disabled"
            )));
        }
        let trimmed_username = username.trim();
        if trimmed_username.is_empty() {
            return Err(CoreError::validation(
                "Username is required",
                Some("username"),
            ));
        }
        // Reject blank passwords so passwordless Jellyfin accounts cannot log in unauthenticated (MED-3).
        if password.is_empty() {
            self.record_login_failure("jellyfin", None, &audit, "empty_password")
                .await;
            return Err(CoreError::Unauthorized(format!(
                "Invalid {label} username or password"
            )));
        }

        let server_url = cfg.jellyfin.server_url.trim().trim_end_matches('/');
        if server_url.is_empty() {
            return Err(CoreError::validation(
                format!("{label} server_url is not configured"),
                Some("jellyfin.server_url"),
            ));
        }
        let validated_base = validate_base_url(server_url, "")
            .map_err(|e| CoreError::External(e.to_string()))?;
        let issuer = normalize_provider_issuer(&validated_base);

        let client = self
            .http
            .get_or_build_no_redirects(cfg.jellyfin.allow_insecure_tls, None)
            .await
            .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;

        let device_id = self.instance_client_id().await?;
        let auth_url = format!("{validated_base}/Users/AuthenticateByName");
        let auth_header = format!(
            "MediaBrowser Client=\"Marquee\", Device=\"Server\", DeviceId=\"{}\", Version=\"{}\"",
            device_id,
            env!("CARGO_PKG_VERSION")
        );
        let res = client
            .post(&auth_url)
            .header("Authorization", &auth_header)
            .header("X-Emby-Authorization", &auth_header)
            .json(&json!({
                "Username": trimmed_username,
                "Pw": password,
            }))
            .send()
            .await
            .map_err(|e| {
                CoreError::External(format!("{label} auth failed: {}", e.without_url()))
            })?;

        if res.status().as_u16() == 401 || res.status().as_u16() == 403 {
            self.record_login_failure("jellyfin", None, &audit, "invalid_credentials")
                .await;
            return Err(CoreError::Unauthorized(format!(
                "Invalid {label} username or password"
            )));
        }
        if !res.status().is_success() {
            return Err(CoreError::External(format!(
                "{label} auth returned HTTP {}",
                res.status()
            )));
        }

        let body: Value = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| CoreError::External(format!("Invalid {label} auth JSON: {e}")))?;
        let jf_user = body
            .get("User")
            .ok_or_else(|| CoreError::External(format!("{label} response missing User object")))?;
        if jf_user
            .pointer("/Policy/IsDisabled")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            self.record_login_failure("jellyfin", None, &audit, "remote_account_disabled")
                .await;
            return Err(CoreError::Unauthorized(format!(
                "This {label} account is disabled"
            )));
        }
        let jf_id = non_empty_trimmed(jf_user.get("Id").and_then(Value::as_str))
            .ok_or_else(|| CoreError::External(format!("{label} User missing Id")))?;
        let jf_name = non_empty_trimmed(jf_user.get("Name").and_then(Value::as_str))
            .unwrap_or(trimmed_username);

        let user_id = self
            .resolve_or_provision_identity(IdentityResolutionInput {
                provider: "jellyfin",
                provider_issuer: &issuer,
                subject: jf_id,
                username_hint: jf_name,
                email: None,
                auto_provision: cfg.jellyfin.auto_provision,
                roles: ResolvedRoles::default_only(&cfg.jellyfin.default_role),
                audit: &audit,
            })
            .await?;

        self.auth
            .issue_session_for_user_with_options(
                user_id,
                "jellyfin",
                Some(jf_id.to_string()),
                audit.ip_address,
                audit.user_agent,
                Some(cfg.session_lifetime_days),
                previous_session_token,
            )
            .await
    }
}
