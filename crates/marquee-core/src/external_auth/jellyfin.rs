//! Jellyfin and Emby credential-delegated external authentication.
//!
//! Owns `test_jellyfin_connection` and `jellyfin_login`, delegating HTTP calls to
//! `marquee_integrations::media_servers::JellyfinAuthClient` and scoping identities by
//! normalized server URL (`provider_issuer`).
//! Does *not* own MediaServer library refresh notifications (`marquee-integrations::media_servers`).
//! Invariants: rejects empty passwords; rejects remote accounts with `Policy.IsDisabled == true`;
//! sends standard `Authorization: MediaBrowser` header (compatible with Jellyfin 10.11/12+ and Emby).

use secrecy::{ExposeSecret, SecretString};

use marquee_integrations::http::validate_base_url;
use marquee_integrations::media_servers::{JellyfinAuthClient, JellyfinAuthError};

use crate::auth::{AuditContext, AuthPrincipal};
use crate::error::CoreError;

use super::identity::{IdentityResolutionInput, ResolvedRoles};
use super::{ExternalAuthService, JellyfinConnectionTestResult, normalize_provider_issuer};

impl ExternalAuthService {
    pub async fn test_jellyfin_connection(
        &self,
        server_url: &str,
        allow_insecure_tls: bool,
    ) -> Result<JellyfinConnectionTestResult, CoreError> {
        let jf_http = JellyfinAuthClient::new(self.http.clone());
        let info = jf_http
            .test_public_info(server_url, allow_insecure_tls)
            .await
            .map_err(|e| match e {
                JellyfinAuthError::Validation(msg) => CoreError::validation(msg, Some("server_url")),
                JellyfinAuthError::InvalidCredentials => CoreError::Unauthorized(e.to_string()),
                JellyfinAuthError::External(msg) => CoreError::External(msg),
            })?;
        Ok(JellyfinConnectionTestResult {
            server_name: info.server_name,
            version: info.version,
        })
    }

    pub async fn jellyfin_login(
        &self,
        username: &str,
        password: &SecretString,
        audit: AuditContext,
    ) -> Result<(AuthPrincipal, String), CoreError> {
        self.jellyfin_login_with_prev(username, password, audit, None)
            .await
    }

    pub async fn jellyfin_login_device(
        &self,
        username: &str,
        password: &SecretString,
        meta: crate::auth::DeviceSessionMeta,
        audit: AuditContext,
    ) -> Result<(AuthPrincipal, crate::auth::DeviceSessionTokens), CoreError> {
        meta.validate()?;
        let (user_id, subject) = self.authenticate_jellyfin_identity(username, password, &audit).await?;
        self.auth
            .issue_device_session_for_user(
                user_id,
                "jellyfin",
                Some(subject),
                meta,
                audit.ip_address,
                audit.user_agent,
            )
            .await
    }

    pub async fn jellyfin_login_with_prev(
        &self,
        username: &str,
        password: &SecretString,
        audit: AuditContext,
        previous_session_token: Option<&str>,
    ) -> Result<(AuthPrincipal, String), CoreError> {
        let cfg = self.settings.get_auth_public().await?;
        let (user_id, subject) = self.authenticate_jellyfin_identity(username, password, &audit).await?;
        self.auth
            .issue_session_for_user_with_options(
                user_id,
                "jellyfin",
                Some(subject),
                audit.ip_address,
                audit.user_agent,
                Some(cfg.session_lifetime_days),
                previous_session_token,
            )
            .await
    }

    async fn authenticate_jellyfin_identity(
        &self,
        username: &str,
        password: &SecretString,
        audit: &AuditContext,
    ) -> Result<(marquee_domain::UserId, String), CoreError> {
        let cfg = self.settings.get_auth_public().await?;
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
        if password.expose_secret().is_empty() {
            self.record_login_failure("jellyfin", None, audit, "empty_password")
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
        let device_id = self.instance_client_id().await?;

        let jf_http = JellyfinAuthClient::new(self.http.clone());
        let jf_user = match jf_http
            .authenticate_by_name(
                &validated_base,
                cfg.jellyfin.allow_insecure_tls,
                &device_id,
                trimmed_username,
                password.expose_secret(),
                label,
            )
            .await
        {
            Ok(user) => user,
            Err(JellyfinAuthError::InvalidCredentials) => {
                self.record_login_failure("jellyfin", None, audit, "invalid_credentials")
                    .await;
                return Err(CoreError::Unauthorized(format!(
                    "Invalid {label} username or password"
                )));
            }
            Err(JellyfinAuthError::Validation(msg)) => {
                return Err(CoreError::validation(msg, Some("jellyfin.server_url")));
            }
            Err(JellyfinAuthError::External(msg)) => return Err(CoreError::External(msg)),
        };

        if jf_user.is_disabled {
            self.record_login_failure("jellyfin", None, audit, "remote_account_disabled")
                .await;
            return Err(CoreError::Unauthorized(format!(
                "This {label} account is disabled"
            )));
        }

        let user_id = self
            .resolve_or_provision_identity(IdentityResolutionInput {
                provider: "jellyfin",
                provider_issuer: &issuer,
                subject: &jf_user.id,
                username_hint: &jf_user.name,
                email: None,
                auto_provision: cfg.jellyfin.auto_provision,
                roles: ResolvedRoles::default_only(&cfg.jellyfin.default_role),
                audit,
            })
            .await?;

        Ok((user_id, jf_user.id))
    }
}
