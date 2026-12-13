use serde_json::{Value, json};

use marquee_integrations::http::{
    DEFAULT_MAX_RESPONSE_BYTES, read_limited_json, redact_urls_in_text, validate_base_url,
};

use crate::auth::{AuditContext, AuthPrincipal};
use crate::error::CoreError;

use super::identity::{IdentityResolutionInput, ResolvedRoles};
use super::{ExternalAuthService, JellyfinConnectionTestResult, non_empty_trimmed};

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

        let server_url = cfg.jellyfin.server_url.trim().trim_end_matches('/');
        if server_url.is_empty() {
            return Err(CoreError::validation(
                format!("{label} server_url is not configured"),
                Some("jellyfin.server_url"),
            ));
        }
        let validated_base = validate_base_url(server_url, "")
            .map_err(|e| CoreError::External(e.to_string()))?;

        let client = self
            .http
            .get_or_build_no_redirects(cfg.jellyfin.allow_insecure_tls, None)
            .await
            .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;

        let device_id = self.instance_client_id().await?;
        let auth_url = format!("{validated_base}/Users/AuthenticateByName");
        let res = client
            .post(&auth_url)
            .header(
                "X-Emby-Authorization",
                format!(
                    "MediaBrowser Client=\"Marquee\", Device=\"Server\", DeviceId=\"{}\", Version=\"{}\"",
                    device_id,
                    env!("CARGO_PKG_VERSION")
                ),
            )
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
        let jf_id = non_empty_trimmed(jf_user.get("Id").and_then(Value::as_str))
            .ok_or_else(|| CoreError::External(format!("{label} User missing Id")))?;
        let jf_name = non_empty_trimmed(jf_user.get("Name").and_then(Value::as_str))
            .unwrap_or(trimmed_username);

        let user_id = self
            .resolve_or_provision_identity(IdentityResolutionInput {
                provider: "jellyfin",
                subject: jf_id,
                username_hint: jf_name,
                email: None,
                auto_provision: cfg.jellyfin.auto_provision,
                roles: ResolvedRoles::default_only(&cfg.jellyfin.default_role),
                audit: &audit,
            })
            .await?;

        self.auth
            .issue_session_for_user(
                user_id,
                "jellyfin",
                audit.ip_address,
                audit.user_agent,
                Some(cfg.session_lifetime_days),
            )
            .await
    }
}
