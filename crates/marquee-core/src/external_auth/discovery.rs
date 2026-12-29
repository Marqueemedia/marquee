//! Plex server discovery and shared-friend listing for admin onboarding.
//!
//! Owns querying configured Plex media servers and Plex.tv friend rosters, cross-referencing
//! them against existing Marquee `user_identities` and active invites. Does *not* create Marquee
//! users or modify grants (`external_auth::grants`) or run Plex OAuth PIN login (`external_auth::plex`).
//! Invariants: all external Plex HTTP calls occur outside DB transactions and redact tokens from errors.

use std::collections::HashMap;

use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;

use marquee_db::entities::{settings as settings_entity, user_identities};
use marquee_domain::{MediaServerId, MediaServerType, UserId};
use marquee_integrations::media_servers::{
    JellyfinAuthClient, JellyfinAuthError, PlexDiscoveryStore,
    plex_discovery::{
        DiscoveredPlexUser, discover_owned_machine_id as discover_plex_owned_machine_id,
        fetch_server_users_with_token as fetch_plex_server_users_with_token,
    },
};

use crate::auth::{AuditContext, AuthPrincipal, record_audit_tx};
use crate::config_store::ConfigStore;
use crate::error::CoreError;
use crate::iam::anti_escalation::{
    lock_admin_role_tx, lock_settings_auth_tx, lock_users_sorted_tx, resolve_actor_context_tx,
};
use crate::iam::{IamService, UserRbacSummary};
use crate::media_servers::MediaServerService;

use super::{
    ExternalAuthService, ExternalAuthUsersView, ExternalLinkedUserView, ExternalServerUserView,
    IdentityMetadata, MarqueeUserOptionView, non_empty_trimmed, normalize_provider_issuer,
    plex_identity_token_aad,
};

pub(crate) const PLEX_DISCOVERY_TOKEN_SETTING_KEY: &str = "auth.plex.discovery_token_enc";
const PLEX_DISCOVERY_TOKEN_AAD: &[u8] = b"setting:auth.plex.discovery_token_enc";
pub(crate) const LEGACY_PLEX_DISCOVERY_TOKEN_AAD: &[u8] =
    b"settings:auth.plex.discovery_token_enc";
pub(crate) const PLEX_DISCOVERY_MACHINE_ID_SETTING_KEY: &str = "auth.plex.discovery_machine_id";
pub(crate) const PLEX_DISCOVERY_CLIENT_ID_SETTING_KEY: &str = "auth.plex.discovery_client_id";

struct ProviderIdentityContext {
    user_map: HashMap<String, UserRbacSummary>,
    ident_by_subject: HashMap<String, user_identities::Model>,
    linked_users: Vec<ExternalLinkedUserView>,
    marquee_users: Vec<MarqueeUserOptionView>,
}

impl ProviderIdentityContext {
    fn linked_summary(&self, external_id: &str) -> (Option<String>, Option<String>, Vec<String>) {
        let linked = self
            .ident_by_subject
            .get(external_id)
            .and_then(|ident| self.user_map.get(&ident.user_id));
        match linked {
            Some(u) => (Some(u.id.to_string()), Some(u.username.clone()), u.roles.clone()),
            None => (None, None, Vec::new()),
        }
    }
}

impl ExternalAuthService {
    async fn load_provider_identity_context(
        &self,
        provider: &str,
        provider_issuer: Option<&str>,
    ) -> Result<ProviderIdentityContext, CoreError> {
        let conn = self.db.read().conn();
        let all_users = IamService::batch_user_rbac_summaries_conn(conn).await?;
        let mut idents_q = user_identities::Entity::find()
            .filter(user_identities::Column::Provider.eq(provider));
        if let Some(issuer) = provider_issuer {
            idents_q = idents_q.filter(user_identities::Column::ProviderIssuer.eq(issuer));
        }
        let idents = idents_q
            .order_by_asc(user_identities::Column::CreatedAt)
            .all(conn)
            .await?;

        let user_map: HashMap<String, UserRbacSummary> = all_users
            .iter()
            .map(|u| (u.id.to_string(), u.clone()))
            .collect();

        let mut ident_by_subject: HashMap<String, user_identities::Model> = HashMap::new();
        let mut linked_users = Vec::new();
        for id in idents {
            if let Some(u) = user_map.get(&id.user_id) {
                let meta = IdentityMetadata::from_json(id.metadata_json.as_deref());
                linked_users.push(ExternalLinkedUserView {
                    provider: provider.to_string(),
                    external_id: id.provider_subject.clone(),
                    external_username: meta.username,
                    external_email: meta.email,
                    user_id: u.id.to_string(),
                    username: u.username.clone(),
                    email: u.email.clone(),
                    roles: u.roles.clone(),
                    created_at: id.created_at.to_rfc3339(),
                });
            }
            ident_by_subject.insert(id.provider_subject.clone(), id);
        }

        let marquee_users = all_users
            .into_iter()
            .filter(|u| !u.disabled)
            .map(|u| MarqueeUserOptionView {
                id: u.id.to_string(),
                username: u.username,
                email: u.email,
                roles: u.roles,
            })
            .collect();

        Ok(ProviderIdentityContext {
            user_map,
            ident_by_subject,
            linked_users,
            marquee_users,
        })
    }

    /// Discovers Plex server users for an authenticated actor. Only persists the global Plex
    /// discovery credentials when `actor.is_effective_admin()` is confirmed both on the principal
    /// and live inside `write_tx`.
    pub async fn list_plex_auth_users_for_actor(
        &self,
        plex_store: &PlexDiscoveryStore,
        actor: &AuthPrincipal,
        discovery_token: Option<&SecretString>,
        machine_id: Option<&str>,
        audit: AuditContext,
    ) -> Result<ExternalAuthUsersView, CoreError> {
        self.list_plex_auth_users_inner(
            plex_store,
            &actor.user_id.to_string(),
            discovery_token.map(SecretString::expose_secret),
            machine_id,
            actor.is_effective_admin().then_some(actor.user_id),
            &audit,
        )
        .await
    }

    pub async fn list_plex_auth_users(
        &self,
        plex_store: &PlexDiscoveryStore,
        caller_user_id: &str,
        discovery_token: Option<&str>,
        machine_id: Option<&str>,
    ) -> Result<ExternalAuthUsersView, CoreError> {
        self.list_plex_auth_users_inner(
            plex_store,
            caller_user_id,
            discovery_token,
            machine_id,
            None,
            &AuditContext::default(),
        )
        .await
    }

    async fn list_plex_auth_users_inner(
        &self,
        plex_store: &PlexDiscoveryStore,
        caller_user_id: &str,
        discovery_token: Option<&str>,
        machine_id: Option<&str>,
        persist_as_admin: Option<UserId>,
        audit: &AuditContext,
    ) -> Result<ExternalAuthUsersView, CoreError> {
        let ctx = self.load_provider_identity_context("plex", Some("")).await?;

        let configured_machine_ids: Vec<String> = self
            .settings
            .get_auth_public()
            .await
            .ok()
            .map(|res| {
                res.plex
                    .allowed_machine_ids
                    .into_iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let explicit_machine_id = non_empty_trimmed(machine_id).map(str::to_string);
        let preferred_machine_id = explicit_machine_id
            .clone()
            .or_else(|| configured_machine_ids.first().cloned());

        let discovered: Vec<DiscoveredPlexUser> = if let Some(dt) =
            non_empty_trimmed(discovery_token)
        {
            let Some((auth_token, client_identifier, api_base_url)) =
                plex_store.resolve_account_session(caller_user_id, dt).await
            else {
                return Err(CoreError::External(
                    "Plex discovery session expired. Please sign in with Plex again.".into(),
                ));
            };

            let resolved_machine_id = match preferred_machine_id {
                Some(mid) => Some(mid),
                None => discover_plex_owned_machine_id(
                    &self.http,
                    &api_base_url,
                    &client_identifier,
                    auth_token.expose_secret(),
                )
                .await
                .map_err(|e| CoreError::External(e.to_string()))?,
            };

            let users = if let Some(ref mid) = resolved_machine_id {
                fetch_plex_server_users_with_token(
                    &self.http,
                    &api_base_url,
                    &client_identifier,
                    auth_token.expose_secret(),
                    mid,
                )
                .await
                .map_err(|e| CoreError::External(e.to_string()))?
            } else {
                Vec::new()
            };

            // Only effective system Admins may persist global Plex discovery credentials (H-8).
            if let Some(admin_uid) = persist_as_admin
                && let Err(err) = self
                    .persist_plex_discovery_credentials(
                        admin_uid,
                        &auth_token,
                        resolved_machine_id.as_deref(),
                        Some(&client_identifier),
                        audit,
                    )
                    .await
            {
                tracing::warn!(
                    error = %err,
                    "Failed to persist encrypted Plex discovery token"
                );
            }

            users
        } else {
            self.discover_plex_users_from_stored_connections(
                caller_user_id,
                explicit_machine_id.as_deref(),
                &configured_machine_ids,
            )
            .await
        };

        let server_users = discovered
            .into_iter()
            .map(|du| {
                let (linked_user_id, linked_username, linked_roles) =
                    ctx.linked_summary(&du.plex_id);
                ExternalServerUserView {
                    external_id: du.plex_id,
                    username: du.username,
                    email: du.email,
                    thumb: du.thumb,
                    is_owner: du.is_owner,
                    is_admin: du.is_owner,
                    disabled: false,
                    linked_user_id,
                    linked_username,
                    linked_roles,
                }
            })
            .collect();

        Ok(ExternalAuthUsersView {
            server_users,
            linked_users: ctx.linked_users,
            marquee_users: ctx.marquee_users,
        })
    }

    async fn persist_plex_discovery_credentials(
        &self,
        actor_id: UserId,
        auth_token: &SecretString,
        machine_id: Option<&str>,
        client_id: Option<&str>,
        audit: &AuditContext,
    ) -> Result<(), CoreError> {
        let trimmed_tok = auth_token.expose_secret().trim();
        if trimmed_tok.is_empty() {
            return Ok(());
        }
        let enc = self
            .secret_key
            .encrypt_with_aad(trimmed_tok, PLEX_DISCOVERY_TOKEN_AAD)?;
        let machine_id_owned = non_empty_trimmed(machine_id).map(str::to_string);
        let client_id_owned = non_empty_trimmed(client_id).map(str::to_string);
        let audit_owned = audit.clone();

        self.db
            .write_tx_retry(|tx| {
                let enc = enc.clone();
                let machine_id_owned = machine_id_owned.clone();
                let client_id_owned = client_id_owned.clone();
                let audit = audit_owned.clone();
                Box::pin(async move {
                    // Canonical PG lock order: Admin role -> settings(auth) -> actor user ->
                    // single upfront sorted batch of all `setting:auth.plex.discovery_*` advisory locks.
                    let _ = lock_admin_role_tx(tx).await?;
                    let _ = lock_settings_auth_tx(tx).await?;
                    lock_users_sorted_tx(tx, &[actor_id]).await?;
                    let lock_client = format!("setting:{PLEX_DISCOVERY_CLIENT_ID_SETTING_KEY}");
                    let lock_machine = format!("setting:{PLEX_DISCOVERY_MACHINE_ID_SETTING_KEY}");
                    let lock_token = format!("setting:{PLEX_DISCOVERY_TOKEN_SETTING_KEY}");
                    marquee_db::acquire_tx_advisory_locks(
                        tx,
                        &[&lock_client, &lock_machine, &lock_token],
                    )
                    .await?;

                    let actor = resolve_actor_context_tx(tx, Some(actor_id), None, false).await?;
                    if !actor.is_some_and(|a| a.is_effective_admin) {
                        return Err(CoreError::Forbidden(
                            "Only Admins can persist global Plex discovery credentials".into(),
                        ));
                    }

                    // Write rows in ascending `settings.key` order (matching `key_rotation.rs` /
                    // `config_restore.rs`): client_id -> machine_id -> token_enc.
                    if let Some(ref cid) = client_id_owned {
                        ConfigStore::upsert_raw_unlocked_tx(
                            tx,
                            PLEX_DISCOVERY_CLIENT_ID_SETTING_KEY,
                            cid.clone(),
                            false,
                            1,
                        )
                        .await?;
                    }
                    if let Some(ref mid) = machine_id_owned {
                        ConfigStore::upsert_raw_unlocked_tx(
                            tx,
                            PLEX_DISCOVERY_MACHINE_ID_SETTING_KEY,
                            mid.clone(),
                            false,
                            1,
                        )
                        .await?;
                    } else {
                        settings_entity::Entity::delete_by_id(
                            PLEX_DISCOVERY_MACHINE_ID_SETTING_KEY,
                        )
                        .exec(tx)
                        .await?;
                    }
                    ConfigStore::upsert_raw_unlocked_tx(
                        tx,
                        PLEX_DISCOVERY_TOKEN_SETTING_KEY,
                        enc,
                        true,
                        1,
                    )
                    .await?;

                    let actor_str = actor_id.to_string();
                    record_audit_tx(
                        tx,
                        Some(&actor_str),
                        "settings.plex_discovery_credentials_updated",
                        Some("plex"),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "machine_id_set": machine_id_owned.is_some(),
                            "client_id_set": client_id_owned.is_some(),
                        })),
                    )
                    .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await?;

        if let Some(ref store) = self.config_store {
            store.invalidate_key(PLEX_DISCOVERY_TOKEN_SETTING_KEY).await;
            store
                .invalidate_key(PLEX_DISCOVERY_MACHINE_ID_SETTING_KEY)
                .await;
            store
                .invalidate_key(PLEX_DISCOVERY_CLIENT_ID_SETTING_KEY)
                .await;
        }
        Ok(())
    }

    async fn load_persisted_plex_discovery_credentials(
        &self,
    ) -> (Option<String>, Option<String>, Option<String>) {
        let conn = self.db.read().conn();
        let rows: HashMap<String, String> = settings_entity::Entity::find()
            .filter(settings_entity::Column::Key.is_in([
                PLEX_DISCOVERY_TOKEN_SETTING_KEY,
                PLEX_DISCOVERY_MACHINE_ID_SETTING_KEY,
                PLEX_DISCOVERY_CLIENT_ID_SETTING_KEY,
            ]))
            .all(conn)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|r| (r.key, r.value_text))
            .collect();

        let token = rows
            .get(PLEX_DISCOVERY_TOKEN_SETTING_KEY)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .and_then(|enc| {
                self.secret_key
                    .decrypt_with_aad(enc, PLEX_DISCOVERY_TOKEN_AAD)
                    .or_else(|_| {
                        self.secret_key
                            .decrypt_with_aad(enc, LEGACY_PLEX_DISCOVERY_TOKEN_AAD)
                    })
                    .ok()
                    .map(|s| s.expose_secret().trim().to_string())
                    .filter(|s| !s.is_empty())
            });
        let machine_id = rows
            .get(PLEX_DISCOVERY_MACHINE_ID_SETTING_KEY)
            .and_then(|s| non_empty_trimmed(Some(s)))
            .map(str::to_string);
        let client_id = rows
            .get(PLEX_DISCOVERY_CLIENT_ID_SETTING_KEY)
            .and_then(|s| non_empty_trimmed(Some(s)))
            .map(str::to_string);

        (token, machine_id, client_id)
    }

    /// Best-effort discovery of Plex server users using stored Plex Auth credentials only:
    /// 1. Persisted encrypted Plex owner discovery token (`auth.plex.discovery_token_enc`)
    /// 2. The authenticated caller's stored Plex Auth token (`user_identities.access_token_enc`)
    ///
    /// Note: Configured Plex Media Server integrations (`media_servers.api_token_enc`) are
    /// intentionally NOT used here — Media Server connections are strictly for library update
    /// notifications and are kept separate from Auth, Users & Roles, and Requests.
    async fn discover_plex_users_from_stored_connections(
        &self,
        caller_user_id: &str,
        explicit_machine_id: Option<&str>,
        configured_machine_ids: &[String],
    ) -> Vec<DiscoveredPlexUser> {
        let mut candidates: Vec<(&'static str, String, Option<String>)> = Vec::new();
        let conn = self.db.read().conn();

        // 0. Persisted encrypted Plex owner discovery token from Settings -> Auth / Requests.
        let (persisted_token, persisted_machine_id, persisted_client_id) =
            self.load_persisted_plex_discovery_credentials().await;
        if let Some(tok) = persisted_token {
            candidates.push(("persisted_plex_discovery", tok, persisted_client_id));
        }

        // 1. Caller's stored Plex OAuth token (from Plex Auth login or Account Plex link).
        if let Ok(Some(ident)) = user_identities::Entity::find()
            .filter(user_identities::Column::UserId.eq(caller_user_id))
            .filter(user_identities::Column::Provider.eq("plex"))
            .one(conn)
            .await
        {
            let is_stale = IdentityMetadata::from_json(ident.metadata_json.as_deref()).token_stale;
            if !is_stale
                && let Some(enc) = ident
                    .access_token_enc
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                let aad = plex_identity_token_aad(ident.id);
                if let Ok(tok) = self.secret_key.decrypt_with_aad(enc, aad.as_bytes()) {
                    let raw = tok.expose_secret().trim().to_string();
                    if !raw.is_empty() && !candidates.iter().any(|(_, existing, _)| existing == &raw)
                    {
                        candidates.push(("user_plex_auth", raw, None));
                    }
                }
            }
        }

        if candidates.is_empty() {
            return Vec::new();
        }

        let Ok(instance_client_id) = self.instance_client_id().await else {
            return Vec::new();
        };
        let api_base = self.plex_api_base.as_str();

        // Build ordered, deduplicated machine IDs to try:
        // 1. Explicit machine_id passed by caller
        // 2. Persisted discovery machine_id (saved when the admin picked a Plex server)
        // 3. Configured allowed_machine_ids from Auth settings
        let mut base_machine_ids: Vec<String> = Vec::new();
        let mut push_unique_mid = |mid: &str| {
            let trimmed = mid.trim();
            if !trimmed.is_empty()
                && !base_machine_ids
                    .iter()
                    .any(|m| m.eq_ignore_ascii_case(trimmed))
            {
                base_machine_ids.push(trimmed.to_string());
            }
        };
        if let Some(mid) = explicit_machine_id {
            push_unique_mid(mid);
        }
        if let Some(ref mid) = persisted_machine_id {
            push_unique_mid(mid);
        }
        for mid in configured_machine_ids {
            push_unique_mid(mid);
        }

        let mut best: Vec<DiscoveredPlexUser> = Vec::new();
        for (source, token, candidate_client_id) in candidates {
            let client_identifier = candidate_client_id
                .as_deref()
                .unwrap_or(&instance_client_id);

            let mut machine_ids_to_try = base_machine_ids.clone();
            if machine_ids_to_try.is_empty()
                && let Ok(Some(discovered_mid)) = discover_plex_owned_machine_id(
                    &self.http,
                    api_base,
                    client_identifier,
                    &token,
                )
                .await
            {
                machine_ids_to_try.push(discovered_mid);
            }

            let mut tried_owned_discovery = base_machine_ids.is_empty();
            let mut idx = 0;
            while idx < machine_ids_to_try.len() {
                let mid = &machine_ids_to_try[idx];
                idx += 1;

                match fetch_plex_server_users_with_token(
                    &self.http,
                    api_base,
                    client_identifier,
                    &token,
                    mid,
                )
                .await
                {
                    Ok(users) => {
                        if users.len() > best.len() {
                            best = users;
                        }
                        if best.len() > 1 {
                            return best;
                        }
                    }
                    Err(e) => {
                        tracing::debug!(
                            source,
                            error = %e,
                            "Stored Plex token could not list server users; trying next machine/source"
                        );
                    }
                }

                // If none of the saved/configured machine IDs returned shared users,
                // fall back to discovering the owned server's machine_id from Plex.
                if idx == machine_ids_to_try.len() && !tried_owned_discovery {
                    tried_owned_discovery = true;
                    if let Ok(Some(discovered_mid)) = discover_plex_owned_machine_id(
                        &self.http,
                        api_base,
                        client_identifier,
                        &token,
                    )
                    .await
                        && !machine_ids_to_try
                            .iter()
                            .any(|m| m.eq_ignore_ascii_case(&discovered_mid))
                    {
                        machine_ids_to_try.push(discovered_mid);
                    }
                }
            }
        }

        best
    }

    /// Lists users from a configured Jellyfin or Emby media server (`GET {base_url}/Users`)
    /// joined with Marquee's `user_identities` table so admins can explicitly grant or revoke access.
    pub async fn list_jellyfin_auth_users(
        &self,
        media_server_id: Option<MediaServerId>,
    ) -> Result<ExternalAuthUsersView, CoreError> {
        let auth_cfg = self.settings.get_auth_public().await?;
        let jf_issuer = normalize_provider_issuer(&auth_cfg.jellyfin.server_url);
        let ctx = self
            .load_provider_identity_context("jellyfin", Some(&jf_issuer))
            .await?;

        let mut server_users = Vec::new();
        if let Some(ms_id) = media_server_id {
            if jf_issuer.is_empty() {
                return Err(CoreError::validation(
                    "Configure and save Jellyfin / Emby Server URL in Auth Settings before listing server users",
                    Some("media_server_id"),
                ));
            }
            let media_servers_svc = self.media_servers.clone().unwrap_or_else(|| {
                MediaServerService::new(
                    self.db.clone(),
                    self.secret_key.clone(),
                    self.http.clone(),
                )
            });
            let server = media_servers_svc
                .get_connection_info(ms_id)
                .await
                .map_err(|e| match e {
                    CoreError::Validation { .. } => CoreError::validation(
                        format!("Media server {} has no API token configured", ms_id.as_i64()),
                        Some("media_server_id"),
                    ),
                    other => other,
                })?;
            if !matches!(
                server.server_type,
                MediaServerType::Jellyfin | MediaServerType::Emby
            ) {
                return Err(CoreError::validation(
                    "Selected media server must be a Jellyfin or Emby server",
                    Some("media_server_id"),
                ));
            }
            if normalize_provider_issuer(&server.base_url) != jf_issuer {
                return Err(CoreError::validation(
                    "Selected Jellyfin / Emby server URL does not match the configured Auth Server URL",
                    Some("media_server_id"),
                ));
            }
            let device_id = crate::config_store::get_instance_client_id_readonly_db(
                &self.db,
                self.config_store.as_ref(),
            )
            .await?;
            let jf_http = JellyfinAuthClient::new(self.http.clone());
            let remote_users = jf_http
                .list_users(
                    &server.base_url,
                    server.allow_insecure_tls,
                    &device_id,
                    server.api_token.expose_secret(),
                )
                .await
                .map_err(|e| match e {
                    JellyfinAuthError::Validation(msg) => {
                        CoreError::validation(msg, Some("base_url"))
                    }
                    JellyfinAuthError::InvalidCredentials => CoreError::Unauthorized(e.to_string()),
                    JellyfinAuthError::External(msg) => CoreError::External(msg),
                })?;

            for ru in remote_users {
                let (linked_user_id, linked_username, linked_roles) = ctx.linked_summary(&ru.id);
                server_users.push(ExternalServerUserView {
                    external_id: ru.id,
                    username: ru.name,
                    email: None,
                    thumb: None,
                    is_owner: ru.is_administrator,
                    is_admin: ru.is_administrator,
                    disabled: ru.is_disabled,
                    linked_user_id,
                    linked_username,
                    linked_roles,
                });
            }
        }

        Ok(ExternalAuthUsersView {
            server_users,
            linked_users: ctx.linked_users,
            marquee_users: ctx.marquee_users,
        })
    }
}
