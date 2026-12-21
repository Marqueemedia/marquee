//! Plex server discovery and shared-friend listing for admin onboarding.
//!
//! Owns querying configured Plex media servers and Plex.tv friend rosters, cross-referencing
//! them against existing Marquee `user_identities` and active invites. Does *not* create Marquee
//! users or modify grants (`external_auth::grants`) or run Plex OAuth PIN login (`external_auth::plex`).
//! Invariants: all external Plex HTTP calls occur outside DB transactions and redact tokens from errors.

use std::collections::HashMap;

use chrono::{DateTime, FixedOffset, Utc};
use sea_orm::{ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, Set};
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde_json::Value;

use marquee_db::entities::{
    media_servers, roles, settings as settings_entity, user_identities, user_roles, users,
};
use marquee_domain::MediaServerId;
use marquee_integrations::http::{
    DEFAULT_MAX_RESPONSE_BYTES, read_limited_json, redact_urls_in_text, reject_cloud_metadata_url,
};
use marquee_integrations::media_servers::{
    PlexDiscoveryStore,
    plex_discovery::{
        DiscoveredPlexUser, discover_owned_machine_id as discover_plex_owned_machine_id,
        fetch_server_users_with_token as fetch_plex_server_users_with_token,
    },
};

use crate::crypto::SecretKey;
use crate::error::CoreError;
use crate::media_servers::decrypt_media_server_token;

use super::{
    ExternalAuthService, ExternalAuthUsersView, ExternalLinkedUserView, ExternalServerUserView,
    MarqueeUserOptionView, non_empty_trimmed, normalize_provider_issuer, plex_identity_token_aad,
};

const PLEX_DISCOVERY_TOKEN_SETTING_KEY: &str = "auth.plex.discovery_token_enc";
const PLEX_DISCOVERY_TOKEN_AAD: &[u8] = b"settings:auth.plex.discovery_token_enc";
const PLEX_DISCOVERY_MACHINE_ID_SETTING_KEY: &str = "auth.plex.discovery_machine_id";
const PLEX_DISCOVERY_CLIENT_ID_SETTING_KEY: &str = "auth.plex.discovery_client_id";

#[derive(Debug, Deserialize)]
struct JellyfinRemoteUser {
    #[serde(rename = "Id")]
    id: String,
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Policy", default)]
    policy: JellyfinRemoteUserPolicy,
}

#[derive(Debug, Default, Deserialize)]
struct JellyfinRemoteUserPolicy {
    #[serde(rename = "IsAdministrator", default)]
    is_administrator: bool,
    #[serde(rename = "IsDisabled", default)]
    is_disabled: bool,
}

struct ProviderIdentityContext {
    user_map: HashMap<String, users::Model>,
    user_roles_map: HashMap<String, Vec<String>>,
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
            Some(u) => (
                Some(u.id.clone()),
                Some(u.username.clone()),
                self.user_roles_map.get(&u.id).cloned().unwrap_or_default(),
            ),
            None => (None, None, Vec::new()),
        }
    }
}

async fn upsert_setting_tx(
    tx: &DatabaseTransaction,
    key: &str,
    value_text: String,
    encrypted: bool,
    now: DateTime<FixedOffset>,
) -> Result<(), CoreError> {
    settings_entity::Entity::insert(settings_entity::ActiveModel {
        key: Set(key.to_string()),
        schema_version: Set(1),
        value_text: Set(value_text),
        encrypted: Set(encrypted),
        updated_at: Set(now),
    })
    .on_conflict(
        sea_orm::sea_query::OnConflict::column(settings_entity::Column::Key)
            .update_columns([
                settings_entity::Column::ValueText,
                settings_entity::Column::Encrypted,
                settings_entity::Column::UpdatedAt,
            ])
            .to_owned(),
    )
    .exec(tx)
    .await?;
    Ok(())
}

impl ExternalAuthService {
    async fn load_provider_identity_context(
        &self,
        provider: &str,
        provider_issuer: Option<&str>,
    ) -> Result<ProviderIdentityContext, CoreError> {
        let conn = self.db.read().conn();
        let all_users = users::Entity::find()
            .order_by_asc(users::Column::Username)
            .all(conn)
            .await?;
        let all_roles = roles::Entity::find()
            .order_by_asc(roles::Column::Name)
            .all(conn)
            .await?;
        let all_user_roles = user_roles::Entity::find().all(conn).await?;
        let mut idents_q = user_identities::Entity::find()
            .filter(user_identities::Column::Provider.eq(provider));
        if let Some(issuer) = provider_issuer {
            idents_q = idents_q.filter(user_identities::Column::ProviderIssuer.eq(issuer));
        }
        let idents = idents_q
            .order_by_asc(user_identities::Column::CreatedAt)
            .all(conn)
            .await?;

        let role_name_by_id: HashMap<i64, String> =
            all_roles.into_iter().map(|r| (r.id, r.name)).collect();
        let mut user_roles_map: HashMap<String, Vec<String>> = HashMap::new();
        for ur in all_user_roles {
            if let Some(rname) = role_name_by_id.get(&ur.role_id) {
                let entry = user_roles_map.entry(ur.user_id).or_default();
                if !entry.contains(rname) {
                    entry.push(rname.clone());
                }
            }
        }
        for role_list in user_roles_map.values_mut() {
            role_list.sort();
        }

        let user_map: HashMap<String, users::Model> =
            all_users.iter().map(|u| (u.id.clone(), u.clone())).collect();

        let mut ident_by_subject: HashMap<String, user_identities::Model> = HashMap::new();
        let mut linked_users = Vec::new();
        for id in idents {
            if let Some(u) = user_map.get(&id.user_id) {
                let meta: Option<Value> = id
                    .metadata_json
                    .as_deref()
                    .and_then(|raw| serde_json::from_str(raw).ok());
                linked_users.push(ExternalLinkedUserView {
                    provider: provider.to_string(),
                    external_id: id.provider_subject.clone(),
                    external_username: meta
                        .as_ref()
                        .and_then(|v| v.get("username"))
                        .and_then(Value::as_str)
                        .and_then(|s| non_empty_trimmed(Some(s)))
                        .map(str::to_string),
                    external_email: meta
                        .as_ref()
                        .and_then(|v| v.get("email"))
                        .and_then(Value::as_str)
                        .and_then(|s| non_empty_trimmed(Some(s)))
                        .map(str::to_string),
                    user_id: u.id.clone(),
                    username: u.username.clone(),
                    email: u.email.clone(),
                    roles: user_roles_map.get(&u.id).cloned().unwrap_or_default(),
                    created_at: id.created_at.to_rfc3339(),
                });
            }
            ident_by_subject.insert(id.provider_subject.clone(), id);
        }

        let marquee_users = all_users
            .into_iter()
            .filter(|u| !u.disabled)
            .map(|u| {
                let roles = user_roles_map.get(&u.id).cloned().unwrap_or_default();
                MarqueeUserOptionView {
                    id: u.id,
                    username: u.username,
                    email: u.email,
                    roles,
                }
            })
            .collect();

        Ok(ProviderIdentityContext {
            user_map,
            user_roles_map,
            ident_by_subject,
            linked_users,
            marquee_users,
        })
    }

    pub async fn list_plex_auth_users(
        &self,
        plex_store: &PlexDiscoveryStore,
        caller_user_id: &str,
        discovery_token: Option<&str>,
        machine_id: Option<&str>,
    ) -> Result<ExternalAuthUsersView, CoreError> {
        let ctx = self.load_provider_identity_context("plex", Some("")).await?;

        let configured_machine_ids: Vec<String> = self
            .settings
            .get_auth()
            .await
            .ok()
            .map(|res| {
                res.settings
                    .plex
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
                    &auth_token,
                )
                .await
                .map_err(|e| CoreError::External(e.to_string()))?,
            };

            let users = if let Some(ref mid) = resolved_machine_id {
                fetch_plex_server_users_with_token(
                    &self.http,
                    &api_base_url,
                    &client_identifier,
                    &auth_token,
                    mid,
                )
                .await
                .map_err(|e| CoreError::External(e.to_string()))?
            } else {
                Vec::new()
            };

            // Persist the verified Plex owner discovery token (encrypted at rest),
            // selected machine ID, and the exact X-Plex-Client-Identifier that minted
            // the PIN token so Auth, Requests, and IAM pages automatically load all
            // Plex server users on refresh without requiring re-login.
            if let Err(err) = self
                .persist_plex_discovery_credentials(
                    &auth_token,
                    resolved_machine_id.as_deref(),
                    Some(&client_identifier),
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
        auth_token: &str,
        machine_id: Option<&str>,
        client_id: Option<&str>,
    ) -> Result<(), CoreError> {
        let trimmed_tok = auth_token.trim();
        if trimmed_tok.is_empty() {
            return Ok(());
        }
        let enc = self
            .secret_key
            .encrypt_with_aad(trimmed_tok, PLEX_DISCOVERY_TOKEN_AAD)?;
        let machine_id_owned = non_empty_trimmed(machine_id).map(str::to_string);
        let client_id_owned = non_empty_trimmed(client_id).map(str::to_string);
        let now = Utc::now().fixed_offset();

        self.db
            .write_tx(|tx| {
                let enc = enc.clone();
                let machine_id_owned = machine_id_owned.clone();
                let client_id_owned = client_id_owned.clone();
                Box::pin(async move {
                    upsert_setting_tx(tx, PLEX_DISCOVERY_TOKEN_SETTING_KEY, enc, true, now).await?;
                    if let Some(mid) = machine_id_owned {
                        upsert_setting_tx(tx, PLEX_DISCOVERY_MACHINE_ID_SETTING_KEY, mid, false, now)
                            .await?;
                    }
                    if let Some(cid) = client_id_owned {
                        upsert_setting_tx(tx, PLEX_DISCOVERY_CLIENT_ID_SETTING_KEY, cid, false, now)
                            .await?;
                    }
                    Ok::<(), CoreError>(())
                })
            })
            .await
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
            let is_stale = ident
                .metadata_json
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .and_then(|v| v.get("token_stale").and_then(Value::as_bool))
                .unwrap_or(false);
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
        secret_key: &SecretKey,
    ) -> Result<ExternalAuthUsersView, CoreError> {
        let auth_cfg = self.settings.get_auth().await?.settings;
        let jf_issuer = normalize_provider_issuer(&auth_cfg.jellyfin.server_url);
        let ctx = self
            .load_provider_identity_context("jellyfin", Some(&jf_issuer))
            .await?;

        let mut server_users = Vec::new();
        if let Some(ms_id) = media_server_id {
            let server = media_servers::Entity::find_by_id(ms_id.as_i64())
                .one(self.db.read().conn())
                .await?
                .ok_or_else(|| {
                    CoreError::NotFound(format!("Media server {} not found", ms_id.as_i64()))
                })?;
            if server.server_type != "jellyfin" && server.server_type != "emby" {
                return Err(CoreError::validation(
                    "Selected media server must be a Jellyfin or Emby server",
                    Some("media_server_id"),
                ));
            }
            let token =
                decrypt_media_server_token(secret_key, server.id, server.api_token_enc.as_deref())
                    .map_err(|e| match e {
                        CoreError::Validation { .. } => CoreError::validation(
                            format!("Media server '{}' has no API token configured", server.name),
                            Some("media_server_id"),
                        ),
                        other => other,
                    })?;

            let base = server.base_url.trim_end_matches('/');
            let users_url = format!("{base}/Users");
            reject_cloud_metadata_url(&users_url)
                .map_err(|e| CoreError::validation(e.to_string(), Some("base_url")))?;
            let client = self
                .http
                .get_or_build_no_redirects(server.allow_insecure_tls, None)
                .await
                .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;
            let res = client
                .get(&users_url)
                .header("Accept", "application/json")
                .header("X-Emby-Token", token.expose_secret())
                .send()
                .await
                .map_err(|e| {
                    CoreError::External(format!(
                        "Failed to fetch users from {}: {}",
                        server.name,
                        e.without_url()
                    ))
                })?;
            if !res.status().is_success() {
                return Err(CoreError::External(format!(
                    "{} returned HTTP {} while listing users",
                    server.name,
                    res.status()
                )));
            }
            let remote_users: Vec<JellyfinRemoteUser> =
                read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
                    .await
                    .map_err(|e| {
                        CoreError::External(format!("Invalid user list from {}: {e}", server.name))
                    })?;

            for ru in remote_users {
                let (linked_user_id, linked_username, linked_roles) = ctx.linked_summary(&ru.id);
                server_users.push(ExternalServerUserView {
                    external_id: ru.id,
                    username: ru.name,
                    email: None,
                    thumb: None,
                    is_owner: ru.policy.is_administrator,
                    is_admin: ru.policy.is_administrator,
                    disabled: ru.policy.is_disabled,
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
