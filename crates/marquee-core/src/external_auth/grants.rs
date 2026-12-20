use std::collections::HashMap;

use chrono::Utc;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set};
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde_json::{Value, json};

use marquee_db::entities::{
    media_servers, roles, sessions, settings as settings_entity, user_identities, user_roles, users,
};
use marquee_domain::{MediaServerId, UserId};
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

use crate::auth::{AuditContext, ensure_not_last_admin, load_principal_conn, record_audit_tx};
use crate::crypto::SecretKey;
use crate::error::{CoreError, is_unique_violation};
use crate::iam::users::{
    ensure_perms_subset, load_roles_effective_permissions_conn, resolve_actor_permissions_tx,
};
use crate::media_servers::decrypt_media_server_token;

use super::identity::{
    allocate_unique_username, build_identity_metadata_json, normalize_and_validate_email,
    validate_subject,
};
use super::{
    ExternalAuthService, ExternalAuthUsersView, ExternalLinkedUserView, ExternalServerUserView,
    GrantExternalUserInput, MarqueeUserOptionView, non_empty_trimmed, plex_identity_token_aad,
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

fn normalize_external_provider(raw: &str) -> Result<&'static str, CoreError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "plex" => Ok("plex"),
        "jellyfin" | "emby" => Ok("jellyfin"),
        other => Err(CoreError::validation(
            format!("Unsupported external auth provider '{other}'"),
            Some("provider"),
        )),
    }
}

impl ExternalAuthService {
    async fn load_provider_identity_context(
        &self,
        provider: &str,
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
        let idents = user_identities::Entity::find()
            .filter(user_identities::Column::Provider.eq(provider))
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
        let ctx = self.load_provider_identity_context("plex").await?;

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
        let machine_id_owned = machine_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let client_id_owned = client_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let now = Utc::now().fixed_offset();

        self.db
            .write_tx(|tx| {
                let enc = enc.clone();
                let machine_id_owned = machine_id_owned.clone();
                let client_id_owned = client_id_owned.clone();
                Box::pin(async move {
                    settings_entity::Entity::insert(settings_entity::ActiveModel {
                        key: Set(PLEX_DISCOVERY_TOKEN_SETTING_KEY.to_string()),
                        schema_version: Set(1),
                        value_text: Set(enc),
                        encrypted: Set(true),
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

                    if let Some(mid) = machine_id_owned {
                        settings_entity::Entity::insert(settings_entity::ActiveModel {
                            key: Set(PLEX_DISCOVERY_MACHINE_ID_SETTING_KEY.to_string()),
                            schema_version: Set(1),
                            value_text: Set(mid),
                            encrypted: Set(false),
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
                    }

                    if let Some(cid) = client_id_owned {
                        settings_entity::Entity::insert(settings_entity::ActiveModel {
                            key: Set(PLEX_DISCOVERY_CLIENT_ID_SETTING_KEY.to_string()),
                            schema_version: Set(1),
                            value_text: Set(cid),
                            encrypted: Set(false),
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
        let token = match settings_entity::Entity::find_by_id(PLEX_DISCOVERY_TOKEN_SETTING_KEY)
            .one(conn)
            .await
        {
            Ok(Some(row)) if !row.value_text.trim().is_empty() => self
                .secret_key
                .decrypt_with_aad(row.value_text.trim(), PLEX_DISCOVERY_TOKEN_AAD)
                .ok()
                .map(|s| s.expose_secret().trim().to_string())
                .filter(|s| !s.is_empty()),
            _ => None,
        };
        let machine_id =
            match settings_entity::Entity::find_by_id(PLEX_DISCOVERY_MACHINE_ID_SETTING_KEY)
                .one(conn)
                .await
            {
                Ok(Some(row)) => {
                    let t = row.value_text.trim();
                    if t.is_empty() {
                        None
                    } else {
                        Some(t.to_string())
                    }
                }
                _ => None,
            };
        let client_id =
            match settings_entity::Entity::find_by_id(PLEX_DISCOVERY_CLIENT_ID_SETTING_KEY)
                .one(conn)
                .await
            {
                Ok(Some(row)) => {
                    let t = row.value_text.trim();
                    if t.is_empty() {
                        None
                    } else {
                        Some(t.to_string())
                    }
                }
                _ => None,
            };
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
        let ctx = self.load_provider_identity_context("jellyfin").await?;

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

    pub async fn grant_external_user_access(
        &self,
        raw_provider: &str,
        input: GrantExternalUserInput,
        actor_id: Option<UserId>,
        audit: AuditContext,
    ) -> Result<ExternalLinkedUserView, CoreError> {
        let provider = normalize_external_provider(raw_provider)?;
        let external_id = validate_subject(&input.external_id, "external_id")?;
        let external_username = input.external_username.trim().to_string();
        let external_email =
            normalize_and_validate_email(input.external_email.as_deref(), "external_email")?;
        let mode = input.mode.trim().to_ascii_lowercase();
        let now = Utc::now().fixed_offset();
        let actor_str = actor_id.map(|u| u.to_string());
        let meta_json = build_identity_metadata_json(&external_username, external_email.as_deref());

        let (user_id, username, email, role_names, ident_created_at, reassigned_from) = self
            .db
            .write_tx(|tx| {
                let external_id = external_id.clone();
                let external_username = external_username.clone();
                let external_email = external_email.clone();
                let mode = mode.clone();
                let marquee_user_id = input.marquee_user_id.clone();
                let role_opt = input.role.clone();
                let meta_json = meta_json.clone();
                let actor_str = actor_str.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    let actor_perms = resolve_actor_permissions_tx(tx, actor_id, None).await?;

                    let existing_ident = user_identities::Entity::find()
                        .filter(user_identities::Column::Provider.eq(provider))
                        .filter(user_identities::Column::ProviderSubject.eq(&external_id))
                        .one(tx)
                        .await?;

                    let target_user = if mode == "link" {
                        let uid = non_empty_trimmed(marquee_user_id.as_deref()).ok_or_else(|| {
                            CoreError::validation(
                                "marquee_user_id is required when mode is 'link'",
                                Some("marquee_user_id"),
                            )
                        })?;
                        let user = users::Entity::find_by_id(uid)
                            .one(tx)
                            .await?
                            .ok_or_else(|| CoreError::NotFound(format!("User {uid} not found")))?;
                        if user.disabled {
                            return Err(CoreError::validation(
                                "Cannot link an external identity to a disabled user",
                                Some("marquee_user_id"),
                            ));
                        }
                        if let Some(ref actor_p) = actor_perms {
                            let target_perms = load_principal_conn(tx, &user).await?.permissions;
                            ensure_perms_subset(
                                actor_p,
                                &target_perms,
                                "Cannot link an external identity to a user with permissions you do not hold",
                            )?;
                        }
                        user
                    } else if mode == "create" {
                        if existing_ident.is_some() {
                            return Err(CoreError::Conflict(format!(
                                "External {provider} identity '{external_id}' is already linked; revoke it or use mode 'link' to reassign"
                            )));
                        }
                        let role_name = non_empty_trimmed(role_opt.as_deref()).unwrap_or("Viewer");
                        let role_row = roles::Entity::find()
                            .filter(roles::Column::Name.eq(role_name))
                            .one(tx)
                            .await?
                            .ok_or_else(|| {
                                CoreError::validation(
                                    format!("Role '{role_name}' does not exist"),
                                    Some("role"),
                                )
                            })?;
                        if let Some(ref actor_p) = actor_perms {
                            let role_perms =
                                load_roles_effective_permissions_conn(tx, &[role_row.id]).await?;
                            ensure_perms_subset(
                                actor_p,
                                &role_perms,
                                "Cannot create an external user with a role holding permissions you do not hold",
                            )?;
                        }

                        let candidate =
                            allocate_unique_username(tx, &external_username, provider).await?;
                        let new_uid = UserId::new_v7().to_string();
                        let created = users::ActiveModel {
                            id: Set(new_uid),
                            username: Set(candidate),
                            email: Set(external_email.clone()),
                            password_hash: Set(None),
                            disabled: Set(false),
                            preferences_json: Set("{}".to_string()),
                            created_at: Set(now),
                            updated_at: Set(now),
                        }
                        .insert(tx)
                        .await
                        .map_err(|e| {
                            if is_unique_violation(&e) {
                                CoreError::Conflict("Username or email already exists".into())
                            } else {
                                CoreError::from(e)
                            }
                        })?;

                        user_roles::ActiveModel {
                            user_id: Set(created.id.clone()),
                            role_id: Set(role_row.id),
                            source: Set("manual".to_string()),
                        }
                        .insert(tx)
                        .await?;

                        created
                    } else {
                        return Err(CoreError::validation(
                            "mode must be 'link' or 'create'",
                            Some("mode"),
                        ));
                    };

                    let mut reassigned_from: Option<String> = None;
                    let ident_created_at = if let Some(existing_ident) = existing_ident {
                        if existing_ident.user_id != target_user.id {
                            if let Some(prev_user) = users::Entity::find_by_id(&existing_ident.user_id)
                                .one(tx)
                                .await?
                            {
                                if let Some(ref actor_p) = actor_perms {
                                    let prev_perms =
                                        load_principal_conn(tx, &prev_user).await?.permissions;
                                    ensure_perms_subset(
                                        actor_p,
                                        &prev_perms,
                                        "Cannot reassign an external identity from a user with permissions you do not hold",
                                    )?;
                                }
                                if prev_user.password_hash.is_none() {
                                    let ident_count = user_identities::Entity::find()
                                        .filter(
                                            user_identities::Column::UserId
                                                .eq(&existing_ident.user_id),
                                        )
                                        .count(tx)
                                        .await?;
                                    if ident_count <= 1
                                        && let Ok(prev_uid) = existing_ident.user_id.parse::<UserId>()
                                    {
                                        ensure_not_last_admin(tx, prev_uid).await?;
                                    }
                                }
                            }
                            sessions::Entity::delete_many()
                                .filter(sessions::Column::UserId.eq(&existing_ident.user_id))
                                .exec(tx)
                                .await?;
                            reassigned_from = Some(existing_ident.user_id.clone());
                        }
                        let orig_created_at = existing_ident.created_at;
                        let mut active: user_identities::ActiveModel = existing_ident.into();
                        active.user_id = Set(target_user.id.clone());
                        active.metadata_json = Set(meta_json);
                        active.updated_at = Set(now);
                        active.update(tx).await?;
                        orig_created_at
                    } else {
                        user_identities::ActiveModel {
                            user_id: Set(target_user.id.clone()),
                            provider: Set(provider.to_string()),
                            provider_subject: Set(external_id.clone()),
                            metadata_json: Set(meta_json),
                            created_at: Set(now),
                            updated_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                        now
                    };

                    let ur_rows = user_roles::Entity::find()
                        .filter(user_roles::Column::UserId.eq(&target_user.id))
                        .all(tx)
                        .await?;
                    let role_ids: Vec<i64> = ur_rows.into_iter().map(|ur| ur.role_id).collect();
                    let role_names: Vec<String> = if role_ids.is_empty() {
                        Vec::new()
                    } else {
                        roles::Entity::find()
                            .filter(roles::Column::Id.is_in(role_ids))
                            .order_by_asc(roles::Column::Name)
                            .all(tx)
                            .await?
                            .into_iter()
                            .map(|r| r.name)
                            .collect()
                    };

                    record_audit_tx(
                        tx,
                        actor_str.as_deref(),
                        &format!("auth.{provider}_access_granted"),
                        Some(provider),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "provider": provider,
                            "external_id": external_id,
                            "mode": mode,
                            "target_user_id": target_user.id,
                        })),
                    )
                    .await?;

                    Ok::<_, CoreError>((
                        target_user.id,
                        target_user.username,
                        target_user.email,
                        role_names,
                        ident_created_at,
                        reassigned_from,
                    ))
                })
            })
            .await?;

        if let Some(prev_uid_str) = reassigned_from
            && let Ok(prev_uid) = prev_uid_str.parse::<UserId>()
        {
            self.auth.sessions().invalidate_user(prev_uid).await;
        }

        Ok(ExternalLinkedUserView {
            provider: provider.to_string(),
            external_id,
            external_username: non_empty_trimmed(Some(&external_username)).map(str::to_string),
            external_email,
            user_id,
            username,
            email,
            roles: role_names,
            created_at: ident_created_at.to_rfc3339(),
        })
    }

    pub async fn revoke_external_user_access(
        &self,
        raw_provider: &str,
        external_id: &str,
        actor_id: Option<UserId>,
        audit: AuditContext,
    ) -> Result<(), CoreError> {
        let provider = normalize_external_provider(raw_provider)?;
        let subject = validate_subject(external_id, "external_id")?;
        let actor_str = actor_id.map(|u| u.to_string());
        let revoked_uid = self
            .db
            .write_tx(|tx| {
                let subject = subject.clone();
                let actor_str = actor_str.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    let actor_perms = resolve_actor_permissions_tx(tx, actor_id, None).await?;
                    let Some(existing) = user_identities::Entity::find()
                        .filter(user_identities::Column::Provider.eq(provider))
                        .filter(user_identities::Column::ProviderSubject.eq(&subject))
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Granted {provider} identity '{subject}' not found"
                        )));
                    };
                    let uid = existing.user_id.clone();
                    if let Some(target_user) = users::Entity::find_by_id(&uid).one(tx).await? {
                        if let Some(ref actor_p) = actor_perms {
                            let target_perms =
                                load_principal_conn(tx, &target_user).await?.permissions;
                            ensure_perms_subset(
                                actor_p,
                                &target_perms,
                                "Cannot revoke an external identity for a user with permissions you do not hold",
                            )?;
                        }
                        if target_user.password_hash.is_none() {
                            let ident_count = user_identities::Entity::find()
                                .filter(user_identities::Column::UserId.eq(&uid))
                                .count(tx)
                                .await?;
                            if ident_count <= 1
                                && let Ok(parsed_uid) = uid.parse::<UserId>()
                            {
                                ensure_not_last_admin(tx, parsed_uid).await?;
                            }
                        }
                    }
                    user_identities::Entity::delete_by_id(existing.id)
                        .exec(tx)
                        .await?;
                    sessions::Entity::delete_many()
                        .filter(sessions::Column::UserId.eq(&uid))
                        .exec(tx)
                        .await?;
                    record_audit_tx(
                        tx,
                        actor_str.as_deref(),
                        &format!("auth.{provider}_access_revoked"),
                        Some(provider),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({
                            "provider": provider,
                            "external_id": subject,
                            "target_user_id": uid,
                        })),
                    )
                    .await?;
                    Ok::<String, CoreError>(uid)
                })
            })
            .await?;

        if let Ok(parsed_uid) = revoked_uid.parse::<UserId>() {
            self.auth.sessions().invalidate_user(parsed_uid).await;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_external_provider_maps_emby_to_jellyfin() {
        assert_eq!(normalize_external_provider("plex").unwrap(), "plex");
        assert_eq!(normalize_external_provider("  PLEX ").unwrap(), "plex");
        assert_eq!(normalize_external_provider("jellyfin").unwrap(), "jellyfin");
        assert_eq!(normalize_external_provider("Emby").unwrap(), "jellyfin");
        assert!(normalize_external_provider("oidc").is_err());
        assert!(normalize_external_provider("").is_err());
    }
}
