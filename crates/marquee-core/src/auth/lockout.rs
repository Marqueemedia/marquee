//! Usable-login checks and last-Admin lockout protection inside write transactions.
//!
//! Owns `AuthLoginPolicySnapshot`, `load_auth_login_policy_tx`, `user_has_usable_login_tx`,
//! and `ensure_not_last_admin`. Does *not* own auth settings updates (`settings/`) or external
//! identity revocation (`iam/`, `external_auth/`).
//! Invariants: canonical PostgreSQL lock order locks `roles(Admin, is_system=true)` BEFORE
//! `users(target_user_id)`; chunks `IN` queries at 500 for SQLite bind safety; ignores
//! whitespace-only Plex machine IDs and non-login providers.

use sea_orm::{ColumnTrait, ConnectionTrait, DatabaseTransaction, EntityTrait, QueryFilter};

use marquee_db::PgLockExt;
use marquee_db::entities::{roles, settings, user_identities, user_roles, users};
use marquee_domain::UserId;
use marquee_domain::permissions::{ROLE_ADMIN, is_login_identity_provider};

use super::normalize_provider_issuer;
use crate::error::CoreError;
use crate::settings::CONFIG_KEY_AUTH;

const LOCKOUT_IN_CHUNK_SIZE: usize = 500;

#[derive(Debug, Clone)]
pub(crate) struct AuthLoginPolicySnapshot {
    pub local_auth_enabled: bool,
    pub oidc_issuer: Option<String>,
    pub plex_usable: bool,
    pub jellyfin_issuer: Option<String>,
    pub forward_auth_enabled: bool,
}

impl AuthLoginPolicySnapshot {
    /// Builds a usable-login snapshot where Forward-Auth counts as usable only when
    /// `cfg.forward_auth.enabled && trusted_proxies_configured` and the effective user header
    /// name is non-empty.
    pub fn from_auth_settings_with_proxy(
        cfg: &crate::settings::AuthSettings,
        trusted_proxies_configured: bool,
    ) -> Self {
        let oidc_issuer = if cfg.oidc.enabled
            && !cfg.oidc.issuer_url.trim().is_empty()
            && !cfg.oidc.client_id.trim().is_empty()
        {
            let norm = normalize_provider_issuer(&cfg.oidc.issuer_url);
            (!norm.is_empty()).then_some(norm)
        } else {
            None
        };
        let plex_usable = cfg.plex.enabled
            && (!cfg.plex.require_server_access
                || cfg
                    .plex
                    .allowed_machine_ids
                    .iter()
                    .any(|s| !s.trim().is_empty()));
        let jellyfin_issuer = if cfg.jellyfin.enabled && !cfg.jellyfin.server_url.trim().is_empty()
        {
            let norm = normalize_provider_issuer(&cfg.jellyfin.server_url);
            (!norm.is_empty()).then_some(norm)
        } else {
            None
        };
        let forward_auth_header_ok = !cfg.forward_auth.effective_headers().0.trim().is_empty();
        Self {
            local_auth_enabled: cfg.local_auth_enabled,
            oidc_issuer,
            plex_usable,
            jellyfin_issuer,
            forward_auth_enabled: cfg.forward_auth.enabled
                && trusted_proxies_configured
                && forward_auth_header_ok,
        }
    }

    /// Returns `true` when an identity row `(provider, provider_issuer)` can actually authenticate
    /// under this auth policy (excluding disabled, unconfigured, fail-closed, or stale-issuer rows).
    pub fn identity_usable(&self, provider: &str, provider_issuer: &str) -> bool {
        if !is_login_identity_provider(provider) {
            return false;
        }
        match provider {
            "oidc" => self
                .oidc_issuer
                .as_deref()
                .is_some_and(|expected| normalize_provider_issuer(provider_issuer) == expected),
            "plex" => self.plex_usable,
            "jellyfin" => self
                .jellyfin_issuer
                .as_deref()
                .is_some_and(|expected| normalize_provider_issuer(provider_issuer) == expected),
            "forward_auth" => self.forward_auth_enabled,
            _ => false,
        }
    }
}

/// Loads the live authentication login policy, failing closed if `settings.auth` JSON is corrupt
/// and treating Forward-Auth as usable only when `env_trusted_proxies_configured` or
/// `settings.general.trusted_proxies` is non-empty.
pub(crate) async fn load_auth_login_policy_tx<C: ConnectionTrait>(
    conn: &C,
    env_trusted_proxies_configured: bool,
) -> Result<AuthLoginPolicySnapshot, CoreError> {
    let auth_cfg = match settings::Entity::find_by_id(CONFIG_KEY_AUTH)
        .one(conn)
        .await?
    {
        None => crate::settings::AuthSettings::default(),
        Some(row) => serde_json::from_str::<crate::settings::AuthSettings>(&row.value_text)
            .map_err(|e| {
                CoreError::Internal(anyhow::anyhow!(
                    "Corrupt settings.auth JSON prevents evaluating login policy: {e}"
                ))
            })?,
    };
    let trusted_proxies_configured = if env_trusted_proxies_configured {
        true
    } else {
        match settings::Entity::find_by_id(crate::settings::CONFIG_KEY_GENERAL)
            .one(conn)
            .await?
        {
            None => false,
            Some(row) => serde_json::from_str::<crate::settings::GeneralSettings>(&row.value_text)
                .map(|g| g.trusted_proxies.iter().any(|s| !s.trim().is_empty()))
                .unwrap_or(false),
        }
    };
    Ok(AuthLoginPolicySnapshot::from_auth_settings_with_proxy(
        &auth_cfg,
        trusted_proxies_configured,
    ))
}

/// Returns `true` when `user` has at least one usable login credential (either a non-empty local
/// password while `local_auth_enabled` is true, or an active issuer-matched login identity in
/// `user_identities`, excluding `exclude_identity_id` if provided). Non-login providers such as
/// `mdblist` and stale-issuer identities never count.
pub(crate) async fn user_has_usable_login_tx<C: ConnectionTrait>(
    conn: &C,
    user: &users::Model,
    policy: &AuthLoginPolicySnapshot,
    exclude_identity_id: Option<i64>,
) -> Result<bool, CoreError> {
    if policy.local_auth_enabled
        && user
            .password_hash
            .as_deref()
            .is_some_and(|h| !h.trim().is_empty())
    {
        return Ok(true);
    }
    let identities = user_identities::Entity::find()
        .filter(user_identities::Column::UserId.eq(&user.id))
        .all(conn)
        .await?;
    Ok(identities.into_iter().any(|ident| {
        exclude_identity_id != Some(ident.id)
            && policy.identity_usable(&ident.provider, &ident.provider_issuer)
    }))
}

/// Verifies that deleting, disabling, demoting, or locking out `target_user_id` will leave at
/// least one *other* enabled `Admin` user with a usable login method.
pub async fn ensure_not_last_admin(
    tx: &DatabaseTransaction,
    target_user_id: UserId,
) -> Result<(), CoreError> {
    ensure_not_last_admin_with_proxy(tx, target_user_id, false).await
}

/// Proxy-aware variant of [`ensure_not_last_admin`] that counts Forward-Auth as usable when
/// `env_trusted_proxies_configured` or `settings.general.trusted_proxies` is non-empty.
pub async fn ensure_not_last_admin_with_proxy(
    tx: &DatabaseTransaction,
    target_user_id: UserId,
    env_trusted_proxies_configured: bool,
) -> Result<(), CoreError> {
    let Some(admin_role) = roles::Entity::find()
        .filter(roles::Column::Name.eq(ROLE_ADMIN))
        .filter(roles::Column::IsSystem.eq(true))
        .lock_exclusive_pg(tx)
        .one(tx)
        .await?
    else {
        return Ok(());
    };

    let Some(target_user) = users::Entity::find_by_id(target_user_id.to_string())
        .lock_exclusive_pg(tx)
        .one(tx)
        .await?
    else {
        return Ok(());
    };
    if target_user.disabled {
        return Ok(());
    }

    let target_has_admin = user_roles::Entity::find()
        .filter(user_roles::Column::UserId.eq(&target_user.id))
        .filter(user_roles::Column::RoleId.eq(admin_role.id))
        .one(tx)
        .await?
        .is_some();
    if !target_has_admin {
        return Ok(());
    }

    let admin_links = user_roles::Entity::find()
        .filter(user_roles::Column::RoleId.eq(admin_role.id))
        .all(tx)
        .await?;
    let mut other_admin_ids: Vec<String> = admin_links
        .into_iter()
        .map(|l| l.user_id)
        .filter(|uid| uid != &target_user.id)
        .collect();
    other_admin_ids.sort();
    other_admin_ids.dedup();

    if other_admin_ids.is_empty() {
        return Err(CoreError::Conflict(
            "Cannot delete, disable, or demote the last active Admin user".to_string(),
        ));
    }

    let policy = load_auth_login_policy_tx(tx, env_trusted_proxies_configured).await?;
    for chunk in other_admin_ids.chunks(LOCKOUT_IN_CHUNK_SIZE) {
        let other_active_admins = users::Entity::find()
            .filter(users::Column::Id.is_in(chunk.to_vec()))
            .filter(users::Column::Disabled.eq(false))
            .all(tx)
            .await?;
        for admin_user in &other_active_admins {
            if user_has_usable_login_tx(tx, admin_user, &policy, None).await? {
                return Ok(());
            }
        }
    }

    Err(CoreError::Conflict(
        "Cannot delete, disable, or demote the last active Admin user with a usable login method"
            .to_string(),
    ))
}
