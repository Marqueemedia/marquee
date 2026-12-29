//! Trusted-proxy Forward-Auth authentication (`Remote-User`, Authentik, Authelia, Tailscale, CF).
//!
//! Owns `authenticate_forward_auth`, resolving/provisioning identities, syncing group-mapped
//! roles, and recording `auth_provider = "forward_auth"` + `auth_subject` on the issued session
//! so `marquee-server` can continuously re-verify live proxy headers on subsequent requests.
//! Does *not* verify TCP peer IP against `TRUSTED_PROXIES` (that runs in `marquee-server`).

use std::collections::BTreeSet;

use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

use marquee_db::entities::{roles, user_roles};
use marquee_domain::UserId;

use crate::auth::{AuditContext, AuthPrincipal};
use crate::error::CoreError;
use crate::settings::ForwardAuthConfig;

use super::identity::{IdentityResolutionInput, resolve_mapped_roles};
use super::{ExternalAuthService, non_empty_trimmed};

impl ExternalAuthService {
    /// Verifies on `ReadDb` that the live proxy `remote_groups` still match the user's synced
    /// `forward_auth` roles when `forward_auth.group_role_map` is configured (`FED-04`).
    /// Returns `false` when live proxy group membership has diverged (e.g. admin demotion in IdP),
    /// signaling middleware to revoke the stale session and force re-authentication.
    pub async fn verify_forward_auth_live_groups(
        &self,
        user_id: UserId,
        remote_groups: &[String],
    ) -> Result<bool, CoreError> {
        let cfg = self.settings.get_auth_public().await?.forward_auth;
        self.verify_forward_auth_live_groups_with_config(user_id, remote_groups, &cfg)
            .await
    }

    /// Same as [`Self::verify_forward_auth_live_groups`] using a caller-supplied
    /// [`ForwardAuthConfig`] snapshot to avoid redundant `settings.auth` lookups on hot paths.
    pub async fn verify_forward_auth_live_groups_with_config(
        &self,
        user_id: UserId,
        remote_groups: &[String],
        cfg: &ForwardAuthConfig,
    ) -> Result<bool, CoreError> {
        let conn = self.db.read().conn();
        let current_role_ids: BTreeSet<i64> = user_roles::Entity::find()
            .filter(user_roles::Column::UserId.eq(user_id.to_string()))
            .filter(user_roles::Column::Source.eq("forward_auth"))
            .all(conn)
            .await?
            .into_iter()
            .map(|ur| ur.role_id)
            .collect();
        if cfg.group_role_map.is_empty() {
            // If `group_role_map` was cleared, any remaining `source = "forward_auth"` role rows
            // are stale and must force re-authentication via `POST /auth/forward` to reconcile.
            return Ok(current_role_ids.is_empty());
        }
        let expected_names: Vec<String> =
            resolve_mapped_roles(remote_groups, &cfg.group_role_map, &cfg.default_role).role_names;
        let expected_role_ids: BTreeSet<i64> = if expected_names.is_empty() {
            BTreeSet::new()
        } else {
            roles::Entity::find()
                .filter(roles::Column::Name.is_in(expected_names))
                .all(conn)
                .await?
                .into_iter()
                .map(|r| r.id)
                .collect()
        };
        Ok(current_role_ids == expected_role_ids)
    }

    /// Authenticate a user via trusted reverse-proxy Forward-Auth headers.
    /// The caller MUST have verified the TCP peer IP against `TRUSTED_PROXIES`.
    pub async fn authenticate_forward_auth(
        &self,
        remote_user: &str,
        remote_email: Option<&str>,
        remote_groups: &[String],
        audit: AuditContext,
    ) -> Result<(AuthPrincipal, String), CoreError> {
        self.authenticate_forward_auth_with_prev(
            remote_user,
            remote_email,
            remote_groups,
            audit,
            None,
        )
        .await
    }

    /// Authenticates via Forward-Auth, revoking any optional prior session cookie on re-login.
    pub async fn authenticate_forward_auth_with_prev(
        &self,
        remote_user: &str,
        remote_email: Option<&str>,
        remote_groups: &[String],
        audit: AuditContext,
        previous_session_token: Option<&str>,
    ) -> Result<(AuthPrincipal, String), CoreError> {
        let cfg = self.settings.get_auth_public().await?;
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
                provider_issuer: "",
                subject,
                username_hint: subject,
                email: non_empty_trimmed(remote_email),
                auto_provision: cfg.forward_auth.auto_provision,
                roles: resolved_roles,
                audit: &audit,
            })
            .await?;

        self.auth
            .issue_session_for_user_with_options(
                user_id,
                "forward_auth",
                Some(subject.to_string()),
                audit.ip_address,
                audit.user_agent,
                Some(cfg.session_lifetime_days),
                previous_session_token,
            )
            .await
    }
}
