//! Authentication provider settings validation, anti-escalation, and atomic persistence.
//!
//! Owns [`validate_and_normalize_auth_settings`], [`check_auth_secret_origin_binding`],
//! [`validate_forward_auth_header_name`], and `SettingsService::{get_auth, get_auth_public,
//! get_auth_secrets, update_auth*}`.
//! Does *not* own login flows (`crate::auth`) or OIDC/Plex/Jellyfin wire clients (`external_auth`).
//! Invariants: canonical PG lock order is Admin role -> `settings.auth`; live actor permissions
//! and usable-Admin lockout checks execute inside `write_tx`.

use std::collections::{BTreeMap, HashSet};

use marquee_db::entities::{roles, sessions, user_roles, users};
use marquee_domain::{UserId, permissions::ROLE_ADMIN};
use marquee_integrations::http::same_url_origin;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

use crate::error::CoreError;

use super::{
    AuthSecrets, AuthSettings, AuthSettingsView, CONFIG_KEY_AUTH, CONFIG_KEY_AUTH_SECRETS,
    SCHEMA_VERSION, SettingsService, UpdateAuthSettingsInput, validate_clean_url,
    validate_optional_secret,
};

fn normalize_group_role_map(map: BTreeMap<String, String>) -> BTreeMap<String, String> {
    map.into_iter()
        .filter_map(|(k, v)| {
            let key = k.trim().to_string();
            (!key.is_empty()).then(|| (key, v.trim().to_string()))
        })
        .collect()
}

fn validate_group_role_map_keys(
    map: &BTreeMap<String, String>,
    field: &'static str,
) -> Result<(), CoreError> {
    if map.len() > 128 {
        return Err(CoreError::validation(
            format!("{field} cannot exceed 128 entries"),
            Some(field),
        ));
    }
    for key in map.keys() {
        if key.len() > 256 || key.chars().any(char::is_control) {
            return Err(CoreError::validation(
                format!("{field} keys must be at most 256 bytes without control characters"),
                Some(field),
            ));
        }
    }
    Ok(())
}

pub fn validate_forward_auth_header_name(name: &str, field: &'static str) -> Result<(), CoreError> {
    if name.is_empty()
        || name.len() > 128
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(CoreError::validation(
            format!("{field} must be a valid HTTP header name (ASCII letters, digits, '-', '_')"),
            Some(field),
        ));
    }
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "host"
            | "cookie"
            | "authorization"
            | "user-agent"
            | "accept"
            | "accept-language"
            | "accept-encoding"
            | "content-type"
            | "content-length"
            | "origin"
            | "referer"
            | "x-forwarded-for"
            | "x-forwarded-host"
            | "x-forwarded-proto"
            | "x-forwarded-port"
            | "x-forwarded-prefix"
            | "x-forwarded-server"
            | "forwarded"
            | "x-real-ip"
            | "cf-connecting-ip"
            | "true-client-ip"
            | "proxy-authorization"
            | "x-api-key"
            | "x-requested-with"
    ) {
        return Err(CoreError::validation(
            format!("{field} cannot use standard or proxy-transport header '{name}'"),
            Some(field),
        ));
    }
    Ok(())
}

/// Validates and normalizes `AuthSettings` in place, returning all referenced role names
/// with their associated field labels for existence/anti-escalation checks.
pub fn validate_and_normalize_auth_settings(
    settings: &mut AuthSettings,
) -> Result<Vec<(&'static str, String)>, CoreError> {
    if settings.session_lifetime_days < 1 || settings.session_lifetime_days > 365 {
        return Err(CoreError::validation(
            "session_lifetime_days must be between 1 and 365",
            Some("session_lifetime_days"),
        ));
    }

    settings.oidc.display_name = settings.oidc.display_name.trim().to_string();
    if settings.oidc.display_name.len() > 64 || settings.oidc.display_name.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "oidc.display_name must be at most 64 characters without control characters",
            Some("oidc.display_name"),
        ));
    }
    settings.oidc.client_id = settings.oidc.client_id.trim().to_string();
    if settings.oidc.client_id.len() > 512 || settings.oidc.client_id.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "oidc.client_id must be at most 512 characters without control characters",
            Some("oidc.client_id"),
        ));
    }
    settings.oidc.scopes = settings.oidc.scopes.trim().to_string();
    if settings.oidc.scopes.is_empty() {
        settings.oidc.scopes = "openid profile email".to_string();
    } else if settings.oidc.scopes.len() > 512 || settings.oidc.scopes.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "oidc.scopes must be at most 512 characters without control characters",
            Some("oidc.scopes"),
        ));
    }
    settings.oidc.group_claim = settings.oidc.group_claim.trim().to_string();
    if settings.oidc.group_claim.len() > 128 || settings.oidc.group_claim.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "oidc.group_claim must be at most 128 characters without control characters",
            Some("oidc.group_claim"),
        ));
    }
    settings.oidc.default_role = settings.oidc.default_role.trim().to_string();
    settings.oidc.group_role_map =
        normalize_group_role_map(std::mem::take(&mut settings.oidc.group_role_map));
    validate_group_role_map_keys(&settings.oidc.group_role_map, "oidc.group_role_map")?;
    if !settings.oidc.issuer_url.trim().is_empty() {
        settings.oidc.issuer_url =
            validate_clean_url(settings.oidc.issuer_url.trim(), "oidc.issuer_url")?;
    } else {
        settings.oidc.issuer_url.clear();
    }
    if settings.oidc.enabled {
        if settings.oidc.issuer_url.is_empty() {
            return Err(CoreError::validation(
                "oidc.issuer_url is required when OIDC is enabled",
                Some("oidc.issuer_url"),
            ));
        }
        if settings.oidc.client_id.is_empty() {
            return Err(CoreError::validation(
                "oidc.client_id is required when OIDC is enabled",
                Some("oidc.client_id"),
            ));
        }
    }

    settings.plex.default_role = settings.plex.default_role.trim().to_string();
    let mut dedup_machines = Vec::new();
    for raw_id in std::mem::take(&mut settings.plex.allowed_machine_ids) {
        let trimmed = raw_id.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.len() > 256 || trimmed.chars().any(char::is_control) {
            return Err(CoreError::validation(
                "plex.allowed_machine_ids entries must be at most 256 characters without control characters",
                Some("plex.allowed_machine_ids"),
            ));
        }
        if !dedup_machines.iter().any(|existing: &String| existing == trimmed) {
            dedup_machines.push(trimmed.to_string());
        }
    }
    settings.plex.allowed_machine_ids = dedup_machines;
    if settings.plex.allowed_machine_ids.len() > 128 {
        return Err(CoreError::validation(
            "plex.allowed_machine_ids cannot exceed 128 entries",
            Some("plex.allowed_machine_ids"),
        ));
    }

    settings.jellyfin.default_role = settings.jellyfin.default_role.trim().to_string();
    if !settings.jellyfin.server_url.trim().is_empty() {
        settings.jellyfin.server_url =
            validate_clean_url(settings.jellyfin.server_url.trim(), "jellyfin.server_url")?;
    } else {
        settings.jellyfin.server_url.clear();
    }
    if settings.jellyfin.enabled && settings.jellyfin.server_url.is_empty() {
        return Err(CoreError::validation(
            "jellyfin.server_url is required when Jellyfin/Emby authentication is enabled",
            Some("jellyfin.server_url"),
        ));
    }

    settings.jellyfin.server_type = settings.jellyfin.server_type.trim().to_ascii_lowercase();
    if settings.jellyfin.server_type.is_empty() {
        settings.jellyfin.server_type = "jellyfin".to_string();
    }
    if !matches!(settings.jellyfin.server_type.as_str(), "jellyfin" | "emby") {
        return Err(CoreError::validation(
            "jellyfin.server_type must be 'jellyfin' or 'emby'",
            Some("jellyfin.server_type"),
        ));
    }

    settings.forward_auth.preset = settings.forward_auth.preset.trim().to_ascii_lowercase();
    if settings.forward_auth.preset.is_empty() {
        settings.forward_auth.preset = "custom".to_string();
    }
    if !matches!(
        settings.forward_auth.preset.as_str(),
        "authelia" | "authentik" | "pangolin" | "tailscale" | "cloudflare" | "custom"
    ) {
        return Err(CoreError::validation(
            "forward_auth.preset must be one of authelia, authentik, pangolin, tailscale, cloudflare, or custom",
            Some("forward_auth.preset"),
        ));
    }
    settings.forward_auth.user_header = settings.forward_auth.user_header.trim().to_string();
    settings.forward_auth.email_header = settings.forward_auth.email_header.trim().to_string();
    settings.forward_auth.groups_header = settings.forward_auth.groups_header.trim().to_string();
    if !settings.forward_auth.user_header.is_empty() {
        validate_forward_auth_header_name(
            &settings.forward_auth.user_header,
            "forward_auth.user_header",
        )?;
    }
    if !settings.forward_auth.email_header.is_empty() {
        validate_forward_auth_header_name(
            &settings.forward_auth.email_header,
            "forward_auth.email_header",
        )?;
    }
    if !settings.forward_auth.groups_header.is_empty() {
        validate_forward_auth_header_name(
            &settings.forward_auth.groups_header,
            "forward_auth.groups_header",
        )?;
    }
    if settings.forward_auth.group_delimiter.len() > 16
        || settings.forward_auth.group_delimiter.chars().any(char::is_control)
    {
        return Err(CoreError::validation(
            "forward_auth.group_delimiter must be at most 16 characters without control characters",
            Some("forward_auth.group_delimiter"),
        ));
    }
    settings.forward_auth.default_role = settings.forward_auth.default_role.trim().to_string();
    settings.forward_auth.group_role_map =
        normalize_group_role_map(std::mem::take(&mut settings.forward_auth.group_role_map));
    validate_group_role_map_keys(
        &settings.forward_auth.group_role_map,
        "forward_auth.group_role_map",
    )?;
    if settings.forward_auth.enabled
        && settings.forward_auth.preset == "custom"
        && settings.forward_auth.user_header.is_empty()
    {
        return Err(CoreError::validation(
            "forward_auth.user_header is required when preset is 'custom'",
            Some("forward_auth.user_header"),
        ));
    }

    let has_external = (settings.oidc.enabled
        && !settings.oidc.issuer_url.is_empty()
        && !settings.oidc.client_id.is_empty())
        || settings.plex.enabled
        || (settings.jellyfin.enabled && !settings.jellyfin.server_url.is_empty())
        || settings.forward_auth.enabled;
    if !settings.local_auth_enabled && !has_external {
        return Err(CoreError::validation(
            "Cannot disable local authentication when no external authentication provider is enabled",
            Some("local_auth_enabled"),
        ));
    }

    let mut role_checks: Vec<(&'static str, String)> = vec![
        ("oidc.default_role", settings.oidc.default_role.clone()),
        ("plex.default_role", settings.plex.default_role.clone()),
        ("jellyfin.default_role", settings.jellyfin.default_role.clone()),
        (
            "forward_auth.default_role",
            settings.forward_auth.default_role.clone(),
        ),
    ];
    for role_name in settings.oidc.group_role_map.values() {
        role_checks.push(("oidc.group_role_map", role_name.clone()));
    }
    for role_name in settings.forward_auth.group_role_map.values() {
        role_checks.push(("forward_auth.group_role_map", role_name.clone()));
    }
    for (field, role_name) in &role_checks {
        if role_name.is_empty() {
            return Err(CoreError::validation(
                "Role name must not be empty",
                Some(*field),
            ));
        }
    }
    Ok(role_checks)
}

/// Checks whether updating `settings.auth` without replacing `oidc_client_secret` would send
/// an existing secret to a different issuer origin. Returns `true` if the secret should be cleared.
pub(crate) fn check_auth_secret_origin_binding(
    prev: &AuthSettings,
    next: &AuthSettings,
    secrets: &AuthSecrets,
    incoming_secret_present: bool,
) -> Result<bool, CoreError> {
    let has_stored_secret = secrets
        .oidc_client_secret
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    if incoming_secret_present || !has_stored_secret {
        return Ok(false);
    }
    let prev_issuer = {
        let t = prev.oidc.issuer_url.trim();
        (!t.is_empty()).then_some(t)
    };
    let next_issuer = {
        let t = next.oidc.issuer_url.trim();
        (!t.is_empty()).then_some(t)
    };
    if !prev.oidc.allow_insecure_tls && next.oidc.allow_insecure_tls {
        return Err(CoreError::validation(
            "Enabling oidc.allow_insecure_tls requires providing a new oidc_client_secret or clearing it explicitly",
            Some("oidc_client_secret"),
        ));
    }
    match (prev_issuer, next_issuer) {
        (Some(p), Some(n)) if same_url_origin(p, n) => Ok(false),
        (None, None) => Ok(false),
        (Some(_), None) => Ok(true),
        (None, Some(_)) | (Some(_), Some(_)) => Err(CoreError::validation(
            "Changing oidc.issuer_url origin requires providing a new oidc_client_secret or clearing it explicitly",
            Some("oidc_client_secret"),
        )),
    }
}

/// Returns `true` when `forward_auth` changes require revoking existing Forward-Auth sessions.
pub(crate) fn forward_auth_change_revokes_sessions(prev: &AuthSettings, next: &AuthSettings) -> bool {
    let prev_fa = &prev.forward_auth;
    let next_fa = &next.forward_auth;
    (prev_fa.enabled && !next_fa.enabled)
        || (prev_fa.enabled
            && (prev_fa.effective_headers() != next_fa.effective_headers()
                || prev_fa.group_role_map != next_fa.group_role_map
                || prev_fa.default_role != next_fa.default_role))
}

/// Ensures at least one active system `Admin` user retains a usable login method under `next_settings`.
pub(crate) async fn ensure_active_admin_has_usable_login_tx(
    tx: &sea_orm::DatabaseTransaction,
    admin_role: &roles::Model,
    next_settings: &AuthSettings,
    trusted_proxies_configured: bool,
) -> Result<(), CoreError> {
    let admin_ids: Vec<String> = user_roles::Entity::find()
        .filter(user_roles::Column::RoleId.eq(admin_role.id))
        .all(tx)
        .await?
        .into_iter()
        .map(|ur| ur.user_id)
        .collect();
    let active_admins = if admin_ids.is_empty() {
        Vec::new()
    } else {
        users::Entity::find()
            .filter(users::Column::Id.is_in(admin_ids))
            .filter(users::Column::Disabled.eq(false))
            .all(tx)
            .await?
    };
    if active_admins.is_empty() {
        return Ok(());
    }

    let next_policy = crate::auth::AuthLoginPolicySnapshot::from_auth_settings_with_proxy(
        next_settings,
        trusted_proxies_configured,
    );
    let oidc_group_maps_admin = !next_settings.oidc.group_claim.trim().is_empty()
        && next_settings
            .oidc
            .group_role_map
            .values()
            .any(|r| r == ROLE_ADMIN);
    let fa_group_maps_admin = !next_settings
        .forward_auth
        .effective_headers()
        .2
        .trim()
        .is_empty()
        && next_settings
            .forward_auth
            .group_role_map
            .values()
            .any(|r| r == ROLE_ADMIN);

    let auto_provisions_admin = (next_policy.oidc_issuer.is_some()
        && next_settings.oidc.auto_provision
        && (next_settings.oidc.default_role == ROLE_ADMIN || oidc_group_maps_admin))
        || (next_policy.plex_usable
            && next_settings.plex.auto_provision
            && next_settings.plex.default_role == ROLE_ADMIN)
        || (next_policy.jellyfin_issuer.is_some()
            && next_settings.jellyfin.auto_provision
            && next_settings.jellyfin.default_role == ROLE_ADMIN)
        || (next_policy.forward_auth_enabled
            && next_settings.forward_auth.auto_provision
            && (next_settings.forward_auth.default_role == ROLE_ADMIN || fa_group_maps_admin));

    if auto_provisions_admin {
        return Ok(());
    }

    for admin_user in &active_admins {
        if crate::auth::user_has_usable_login_tx(tx, admin_user, &next_policy, None).await? {
            return Ok(());
        }
    }

    let field = if !next_settings.local_auth_enabled {
        "local_auth_enabled"
    } else {
        "auth"
    };
    Err(CoreError::validation(
        "This authentication configuration would leave zero active Admin accounts with a usable login method",
        Some(field),
    ))
}

impl SettingsService {
    pub async fn get_auth_secrets(&self) -> Result<AuthSecrets, CoreError> {
        Ok(self
            .config
            .get_json::<AuthSecrets>(CONFIG_KEY_AUTH_SECRETS)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default())
    }

    /// Loads public (non-secret) auth settings without decrypting `CONFIG_KEY_AUTH_SECRETS`.
    pub async fn get_auth_public(&self) -> Result<AuthSettings, CoreError> {
        Ok(self
            .config
            .get_json::<AuthSettings>(CONFIG_KEY_AUTH)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default())
    }

    pub async fn get_auth(&self) -> Result<AuthSettingsView, CoreError> {
        let settings = self.get_auth_public().await?;
        let secrets = self.get_auth_secrets().await?;
        Ok(AuthSettingsView {
            settings,
            has_oidc_client_secret: secrets
                .oidc_client_secret
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
        })
    }

    pub async fn update_auth(
        &self,
        input: UpdateAuthSettingsInput,
    ) -> Result<AuthSettingsView, CoreError> {
        self.update_auth_for_actor_context(input, None, None).await
    }

    pub async fn update_auth_for_actor_context(
        &self,
        input: UpdateAuthSettingsInput,
        actor_id: Option<UserId>,
        actor_permissions: Option<&std::collections::BTreeSet<String>>,
    ) -> Result<AuthSettingsView, CoreError> {
        let (view, _) = self
            .update_auth_for_actor_context_with_revocation(input, actor_id, actor_permissions)
            .await?;
        Ok(view)
    }

    /// Updates auth settings atomically inside `write_tx`. Returns `(view, forward_auth_revoked)`
    /// where `forward_auth_revoked` is `true` when existing `forward_auth` DB sessions were
    /// deleted (caller must invalidate `SessionStore` post-commit).
    pub async fn update_auth_for_actor_context_with_revocation(
        &self,
        input: UpdateAuthSettingsInput,
        actor_id: Option<UserId>,
        actor_permissions: Option<&std::collections::BTreeSet<String>>,
    ) -> Result<(AuthSettingsView, bool), CoreError> {
        self.update_auth_for_actor_context_with_proxy(input, actor_id, actor_permissions, false)
            .await
    }

    /// Updates auth settings atomically inside `write_tx`, accounting for whether
    /// `TRUSTED_PROXIES` is configured via environment fallback (combined with DB
    /// `settings.general.trusted_proxies` inside `tx`) when evaluating Forward-Auth lockout.
    pub async fn update_auth_for_actor_context_with_proxy(
        &self,
        mut input: UpdateAuthSettingsInput,
        actor_id: Option<UserId>,
        actor_permissions: Option<&std::collections::BTreeSet<String>>,
        env_trusted_proxies_configured: bool,
    ) -> Result<(AuthSettingsView, bool), CoreError> {
        let owned_role_checks = validate_and_normalize_auth_settings(&mut input.settings)?;
        let incoming_secret = input
            .oidc_client_secret
            .as_ref()
            .map(|s| validate_optional_secret(s, "oidc_client_secret", 4096))
            .transpose()?;
        let unique_role_names: Vec<String> = owned_role_checks
            .iter()
            .map(|(_, name)| name.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();

        let next_settings = input.settings;
        let actor_perms_cap = actor_permissions.cloned();
        let config_store = self.config.clone();

        let (has_oidc_client_secret, secret_changed, forward_auth_revoked) = self
            .config
            .db()
            .write_tx_retry(|tx| {
                let owned_role_checks = owned_role_checks.clone();
                let unique_role_names = unique_role_names.clone();
                let next_settings = next_settings.clone();
                let incoming_secret = incoming_secret.clone();
                let actor_perms_cap = actor_perms_cap.clone();
                let config_store = config_store.clone();
                Box::pin(async move {
                    // Canonical PG lock order: Admin role -> settings(auth) -> advisory locks.
                    let admin_role = crate::iam::anti_escalation::lock_admin_role_tx(tx).await?;
                    let _ = crate::iam::anti_escalation::lock_settings_auth_tx(tx).await?;
                    let lock_a = format!("setting:{CONFIG_KEY_AUTH}");
                    let lock_b = format!("setting:{CONFIG_KEY_AUTH_SECRETS}");
                    marquee_db::acquire_tx_advisory_locks(tx, &[&lock_a, &lock_b]).await?;

                    let live_actor = crate::iam::resolve_actor_context_tx(
                        tx,
                        actor_id,
                        actor_perms_cap.as_ref(),
                        false,
                    )
                    .await?;
                    if let Some(ref actor) = live_actor {
                        if !actor.permissions.contains("system.settings") {
                            return Err(CoreError::Forbidden(
                                "Missing required permission 'system.settings'".into(),
                            ));
                        }
                        if !actor.permissions.contains("system.users") {
                            return Err(CoreError::Forbidden(
                                "Missing required permission 'system.users'".into(),
                            ));
                        }
                        if !actor.is_effective_admin {
                            return Err(CoreError::Forbidden(
                                "Only Admins can modify authentication provider settings".into(),
                            ));
                        }
                    }

                    if actor_id.is_some()
                        && let Some(ref ar) = admin_role
                    {
                        let general: super::GeneralSettings = config_store
                            .get_json_tx(tx, super::CONFIG_KEY_GENERAL)
                            .await?
                            .unwrap_or_default();
                        let trusted_proxies_configured =
                            env_trusted_proxies_configured || !general.trusted_proxies.is_empty();
                        ensure_active_admin_has_usable_login_tx(
                            tx,
                            ar,
                            &next_settings,
                            trusted_proxies_configured,
                        )
                        .await?;
                    }

                    let found_roles: std::collections::HashMap<String, roles::Model> =
                        roles::Entity::find()
                            .filter(roles::Column::Name.is_in(unique_role_names))
                            .all(tx)
                            .await?
                            .into_iter()
                            .map(|r| (r.name.clone(), r))
                            .collect();

                    for (field, role_name) in &owned_role_checks {
                        let Some(role_row) = found_roles.get(role_name) else {
                            return Err(CoreError::validation(
                                format!("Role '{role_name}' does not exist"),
                                Some(*field),
                            ));
                        };
                        if let Some(ref actor) = live_actor {
                            if role_row.is_system && !actor.is_effective_admin {
                                return Err(CoreError::Forbidden(format!(
                                    "Only Admins can configure '{field}' to assign system role '{role_name}'"
                                )));
                            }
                            let role_perms = crate::iam::load_roles_effective_permissions_conn(
                                tx,
                                &[role_row.id],
                            )
                            .await?;
                            crate::iam::ensure_perms_subset(
                                &actor.permissions,
                                &role_perms,
                                &format!(
                                    "Cannot configure '{field}' with role '{role_name}' holding permissions you do not hold"
                                ),
                            )?;
                        }
                    }

                    let prev_auth: AuthSettings = config_store
                        .get_json_tx(tx, CONFIG_KEY_AUTH)
                        .await?
                        .unwrap_or_default();
                    let mut secrets: AuthSecrets = config_store
                        .get_secret_json_tx(tx, CONFIG_KEY_AUTH_SECRETS)
                        .await?
                        .unwrap_or_default();
                    let mut secret_changed = check_auth_secret_origin_binding(
                        &prev_auth,
                        &next_settings,
                        &secrets,
                        incoming_secret.is_some(),
                    )?;
                    if secret_changed {
                        secrets.oidc_client_secret = None;
                    }
                    if let Some(val) = incoming_secret {
                        secrets.oidc_client_secret = val;
                        secret_changed = true;
                    }

                    let forward_auth_revoked =
                        forward_auth_change_revokes_sessions(&prev_auth, &next_settings);
                    if forward_auth_revoked {
                        sessions::Entity::delete_many()
                            .filter(sessions::Column::AuthProvider.eq("forward_auth"))
                            .exec(tx)
                            .await?;
                    }

                    config_store
                        .upsert_json_tx(tx, CONFIG_KEY_AUTH, &next_settings, SCHEMA_VERSION)
                        .await?;
                    if secret_changed {
                        config_store
                            .upsert_secret_json_tx(
                                tx,
                                CONFIG_KEY_AUTH_SECRETS,
                                &secrets,
                                SCHEMA_VERSION,
                            )
                            .await?;
                    }
                    let has_secret = secrets
                        .oidc_client_secret
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty());
                    Ok::<(bool, bool, bool), CoreError>((
                        has_secret,
                        secret_changed,
                        forward_auth_revoked,
                    ))
                })
            })
            .await?;

        if secret_changed {
            self.config
                .invalidate_keys(&[CONFIG_KEY_AUTH, CONFIG_KEY_AUTH_SECRETS])
                .await;
        } else {
            self.config.invalidate_key(CONFIG_KEY_AUTH).await;
        }

        Ok((
            AuthSettingsView {
                settings: next_settings,
                has_oidc_client_secret,
            },
            forward_auth_revoked,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forward_auth_header_validator_rejects_transport_headers() {
        for bad in [
            "Forwarded",
            "True-Client-IP",
            "X-Forwarded-Port",
            "X-Forwarded-Prefix",
            "X-Forwarded-Server",
            "Proxy-Authorization",
        ] {
            assert!(
                validate_forward_auth_header_name(bad, "forward_auth.user_header").is_err(),
                "expected rejection for header {bad}"
            );
        }
        assert!(
            validate_forward_auth_header_name("Remote-User", "forward_auth.user_header").is_ok()
        );
    }

    #[test]
    fn validate_auth_settings_deduplicates_machine_ids_and_rejects_control_chars() {
        let mut s = AuthSettings::default();
        s.plex.allowed_machine_ids = vec![
            " mach-1 ".to_string(),
            "".to_string(),
            "mach-1".to_string(),
            "mach-2".to_string(),
        ];
        s.oidc.scopes = "   ".to_string();
        validate_and_normalize_auth_settings(&mut s).unwrap();
        assert_eq!(s.plex.allowed_machine_ids, vec!["mach-1", "mach-2"]);
        assert_eq!(s.oidc.scopes, "openid profile email");

        let mut bad_scopes = AuthSettings::default();
        bad_scopes.oidc.scopes = "openid\r\nprofile".to_string();
        assert!(validate_and_normalize_auth_settings(&mut bad_scopes).is_err());

        let mut bad_delim = AuthSettings::default();
        bad_delim.forward_auth.group_delimiter = ",\n".to_string();
        assert!(validate_and_normalize_auth_settings(&mut bad_delim).is_err());

        // Empty header name must be rejected directly by validator.
        assert!(validate_forward_auth_header_name("", "forward_auth.user_header").is_err());

        // Oversized or control-char group_role_map keys rejected.
        let mut bad_group = AuthSettings::default();
        bad_group
            .oidc
            .group_role_map
            .insert("g".repeat(257), "User".to_string());
        assert!(validate_and_normalize_auth_settings(&mut bad_group).is_err());

        // Enabled OIDC / Jellyfin require non-empty URL/client_id.
        let mut oidc_incomplete = AuthSettings::default();
        oidc_incomplete.oidc.enabled = true;
        assert!(validate_and_normalize_auth_settings(&mut oidc_incomplete).is_err());

        let mut jf_incomplete = AuthSettings::default();
        jf_incomplete.jellyfin.enabled = true;
        assert!(validate_and_normalize_auth_settings(&mut jf_incomplete).is_err());

        // Weakening OIDC TLS with stored secret must require re-supplying or clearing secret.
        let mut prev = AuthSettings::default();
        prev.oidc.issuer_url = "https://idp.example.com".to_string();
        let mut next = prev.clone();
        next.oidc.allow_insecure_tls = true;
        let secrets = AuthSecrets {
            oidc_client_secret: Some("stored-secret".to_string()),
        };
        assert!(check_auth_secret_origin_binding(&prev, &next, &secrets, false).is_err());
        assert!(!check_auth_secret_origin_binding(&prev, &next, &secrets, true).unwrap());
    }
}
