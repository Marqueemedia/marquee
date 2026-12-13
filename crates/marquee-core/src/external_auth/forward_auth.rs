use crate::auth::{AuditContext, AuthPrincipal};
use crate::error::CoreError;

use super::identity::{IdentityResolutionInput, resolve_mapped_roles};
use super::{ExternalAuthService, non_empty_trimmed};

impl ExternalAuthService {
    /// Authenticate a user via trusted reverse-proxy Forward-Auth headers.
    /// The caller MUST have verified the TCP peer IP against `TRUSTED_PROXIES`.
    pub async fn authenticate_forward_auth(
        &self,
        remote_user: &str,
        remote_email: Option<&str>,
        remote_groups: &[String],
        audit: AuditContext,
    ) -> Result<(AuthPrincipal, String), CoreError> {
        let cfg = self.settings.get_auth().await?.settings;
        if !cfg.forward_auth.enabled {
            return Err(CoreError::Forbidden("Forward-Auth is disabled".into()));
        }
        let subject = remote_user.trim();
        if subject.is_empty() {
            self.record_login_failure("forward_auth", None, &audit, "missing_user_header")
                .await;
            return Err(CoreError::Unauthorized(
                "Missing Forward-Auth user header".into(),
            ));
        }

        let resolved_roles = resolve_mapped_roles(
            remote_groups,
            &cfg.forward_auth.group_role_map,
            &cfg.forward_auth.default_role,
        );

        let user_id = self
            .resolve_or_provision_identity(IdentityResolutionInput {
                provider: "forward_auth",
                subject,
                username_hint: subject,
                email: non_empty_trimmed(remote_email),
                auto_provision: cfg.forward_auth.auto_provision,
                roles: resolved_roles,
                audit: &audit,
            })
            .await?;

        self.auth
            .issue_session_for_user(
                user_id,
                "forward_auth",
                audit.ip_address,
                audit.user_agent,
                Some(cfg.session_lifetime_days),
            )
            .await
    }
}
