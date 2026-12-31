//! Plex OAuth PIN authentication, account linking, and shared Plex.tv PIN/user HTTP helpers.
//!
//! Owns `plex_start`/`plex_poll` login flows, `plex_link_start`/`plex_link_poll` account linking,
//! `unlink_plex_account`, and crate-internal `create_plex_pin` / `poll_plex_pin` /
//! `fetch_plex_user` / `verify_plex_server_access` helpers reused by `invites::redeem`.
//! Does *not* own Plex server friend discovery (`external_auth::discovery`) or bulk Plex user
//! provisioning (`external_auth::grants`).
//! Invariants: fails closed when `plex.require_server_access && allowed_machine_ids.is_empty()`;
//! never lets `plex_link_poll` overwrite an existing identity's `provider_subject` with a
//! different Plex account; verifies usable remaining login methods (ignoring `mdblist` and
//! honoring `local_auth_enabled`) before unlinking; uses `provider = "plex"` in `audit_logs`.

use chrono::Utc;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use secrecy::{ExposeSecret, SecretString};

use marquee_db::entities::{sessions, user_identities, users};
use marquee_domain::UserId;
use marquee_integrations::http::HttpClientFactory;
use marquee_integrations::media_servers::{
    PlexPinCreated, PlexTvClient, PlexTvError, PlexUserProfile,
};

use subtle::ConstantTimeEq;

use crate::auth::{
    AuditContext, load_auth_login_policy_tx, record_audit_tx, user_has_usable_login_tx,
};
use crate::crypto::generate_opaque_token;
use crate::error::{CoreError, is_unique_violation};
use crate::iam::anti_escalation::{lock_admin_role_tx, lock_users_sorted_tx};

use super::identity::{IdentityResolutionInput, ResolvedRoles, validate_subject};
use super::{
    ExternalAuthService, IdentityMetadata, PlexAccountLinkPollResponse, PlexAccountLinkStatus,
    PlexLoginPinResponse, PlexLoginPollResponse, non_empty_trimmed, plex_identity_token_aad,
};

#[derive(Clone)]
pub(super) struct PendingPlexLoginPin {
    code: String,
    poll_nonce: String,
    client_identifier: String,
    api_base_url: String,
    is_device: bool,
}

/// Verifies a client-supplied Plex PIN cookie nonce against the server-stored value in constant time.
pub(crate) fn verify_poll_nonce(expected: &str, supplied: &str) -> bool {
    if expected.is_empty() || supplied.is_empty() {
        return false;
    }
    expected.as_bytes().ct_eq(supplied.as_bytes()).into()
}

#[derive(Clone)]
pub(super) struct PendingPlexLinkPin {
    user_id: UserId,
    code: String,
    client_identifier: String,
    api_base_url: String,
}

fn build_plex_metadata_json(
    existing: Option<&str>,
    username: Option<&str>,
    email: Option<&str>,
    token_stale: bool,
) -> Option<String> {
    let mut meta = IdentityMetadata::from_json(existing);
    if let Some(u) = non_empty_trimmed(username) {
        meta.username = Some(u.to_string());
    }
    if let Some(em) = non_empty_trimmed(email) {
        meta.email = Some(em.to_string());
    }
    meta.token_stale = token_stale;
    Some(meta.to_json_string())
}

fn parse_plex_metadata(raw: Option<&str>) -> (Option<String>, Option<String>, bool) {
    let meta = IdentityMetadata::from_json(raw);
    (meta.username, meta.email, meta.token_stale)
}

/// Creates a strong Plex OAuth PIN via [`PlexTvClient`].
/// Shared across Plex login, account linking, and Plex invite redemption.
pub(crate) async fn create_plex_pin(
    http: &HttpClientFactory,
    base_url: &str,
    client_identifier: &str,
) -> Result<PlexPinCreated, CoreError> {
    PlexTvClient::new(http.clone(), base_url, client_identifier)
        .create_pin()
        .await
        .map_err(|e| CoreError::External(e.to_string()))
}

/// Polls a pending Plex OAuth PIN via [`PlexTvClient`] and returns `Some(auth_token)` once authorized.
pub(crate) async fn poll_plex_pin(
    http: &HttpClientFactory,
    base_url: &str,
    client_identifier: &str,
    pin_id: i64,
    code: &str,
) -> Result<Option<SecretString>, CoreError> {
    PlexTvClient::new(http.clone(), base_url, client_identifier)
        .poll_pin(pin_id, code)
        .await
        .map_err(|e| CoreError::External(e.to_string()))
}

/// Fetches the authenticated Plex account profile via [`PlexTvClient`].
pub(crate) async fn fetch_plex_user(
    http: &HttpClientFactory,
    base_url: &str,
    client_identifier: &str,
    auth_token: &str,
) -> Result<PlexUserProfile, CoreError> {
    PlexTvClient::new(http.clone(), base_url, client_identifier)
        .fetch_user(auth_token)
        .await
        .map_err(|e| match e {
            PlexTvError::Unauthorized(msg) | PlexTvError::PinExpired(msg) => {
                CoreError::Unauthorized(msg)
            }
            PlexTvError::Forbidden { message, .. } => CoreError::Forbidden(message),
            PlexTvError::External(msg) => CoreError::External(msg),
        })
}

/// Verifies that the Plex token has access to at least one configured allowed Plex server
/// via [`PlexTvClient`]. Fails closed when `require_server_access == true` and
/// `raw_allowed_machine_ids` is empty (FED-05).
pub(crate) async fn verify_plex_server_access(
    http: &HttpClientFactory,
    base_url: &str,
    client_identifier: &str,
    auth_token: &str,
    require_server_access: bool,
    raw_allowed_machine_ids: &[String],
) -> Result<(), (&'static str, CoreError)> {
    PlexTvClient::new(http.clone(), base_url, client_identifier)
        .verify_server_access(auth_token, require_server_access, raw_allowed_machine_ids)
        .await
        .map_err(|e| match e {
            PlexTvError::Forbidden { reason, message } => (reason, CoreError::Forbidden(message)),
            PlexTvError::Unauthorized(msg) | PlexTvError::PinExpired(msg) => {
                ("unauthorized", CoreError::Unauthorized(msg))
            }
            PlexTvError::External(msg) => ("resources_lookup_failed", CoreError::External(msg)),
        })
}

impl ExternalAuthService {
    pub async fn plex_start(&self) -> Result<PlexLoginPinResponse, CoreError> {
        self.plex_start_inner(false).await
    }

    async fn plex_start_inner(&self, is_device: bool) -> Result<PlexLoginPinResponse, CoreError> {
        let cfg = self.settings.get_auth().await?.settings;
        if !cfg.plex.enabled {
            return Err(CoreError::Forbidden(
                "Plex authentication is disabled".into(),
            ));
        }
        let base = self.plex_api_base.clone();
        let client_identifier = self.instance_client_id().await?;
        let pin = create_plex_pin(&self.http, &base, &client_identifier).await?;
        let poll_nonce = generate_opaque_token();

        self.plex_pins
            .insert(
                pin.id,
                PendingPlexLoginPin {
                    code: pin.code.clone(),
                    poll_nonce: poll_nonce.clone(),
                    client_identifier,
                    api_base_url: base,
                    is_device,
                },
            )
            .await;

        Ok(PlexLoginPinResponse {
            pin_id: pin.id,
            code: pin.code,
            auth_url: pin.auth_url,
            poll_nonce: Some(poll_nonce),
        })
    }

    pub async fn plex_poll(
        &self,
        pin_id: i64,
        poll_nonce: &str,
        audit: AuditContext,
    ) -> Result<(PlexLoginPollResponse, Option<String>), CoreError> {
        self.plex_poll_with_prev(pin_id, poll_nonce, audit, None)
            .await
    }

    pub async fn plex_start_device(
        &self,
    ) -> Result<super::DevicePlexStartResponse, CoreError> {
        let pin = self.plex_start_inner(true).await?;
        let poll_nonce = pin.poll_nonce.ok_or_else(|| {
            CoreError::Internal(anyhow::anyhow!("Missing poll_nonce for device Plex PIN"))
        })?;
        Ok(super::DevicePlexStartResponse {
            pin_id: pin.pin_id,
            code: pin.code,
            auth_url: pin.auth_url,
            poll_nonce,
        })
    }

    pub async fn plex_poll_device(
        &self,
        pin_id: i64,
        poll_nonce: &str,
        meta: crate::auth::DeviceSessionMeta,
        audit: AuditContext,
    ) -> Result<super::DevicePlexPollResponse, CoreError> {
        meta.validate()?;
        let Some((user_id, subject)) =
            self.authenticate_plex_pin(pin_id, poll_nonce, true, &audit).await?
        else {
            return Ok(super::DevicePlexPollResponse {
                authorized: false,
                principal: None,
                tokens: None,
            });
        };
        let (principal, tokens) = self
            .auth
            .issue_device_session_for_user(
                user_id,
                "plex",
                Some(subject),
                meta,
                audit.ip_address,
                audit.user_agent,
            )
            .await?;
        Ok(super::DevicePlexPollResponse {
            authorized: true,
            principal: Some(principal),
            tokens: Some(tokens),
        })
    }

    pub async fn plex_poll_with_prev(
        &self,
        pin_id: i64,
        poll_nonce: &str,
        audit: AuditContext,
        previous_session_token: Option<&str>,
    ) -> Result<(PlexLoginPollResponse, Option<String>), CoreError> {
        let cfg = self.settings.get_auth().await?.settings;
        let Some((user_id, subject)) =
            self.authenticate_plex_pin(pin_id, poll_nonce, false, &audit).await?
        else {
            return Ok((
                PlexLoginPollResponse {
                    authorized: false,
                    principal: None,
                },
                None,
            ));
        };
        let (principal, session_token) = self
            .auth
            .issue_session_for_user_with_options(
                user_id,
                "plex",
                Some(subject),
                audit.ip_address,
                audit.user_agent,
                Some(cfg.session_lifetime_days),
                previous_session_token,
            )
            .await?;

        Ok((
            PlexLoginPollResponse {
                authorized: true,
                principal: Some(principal),
            },
            Some(session_token),
        ))
    }

    async fn authenticate_plex_pin(
        &self,
        pin_id: i64,
        poll_nonce: &str,
        expected_device: bool,
        audit: &AuditContext,
    ) -> Result<Option<(UserId, String)>, CoreError> {
        let cfg = self.settings.get_auth().await?.settings;
        if !cfg.plex.enabled {
            return Err(CoreError::Forbidden(
                "Plex authentication is disabled".into(),
            ));
        }
        let Some(pending) = self.plex_pins.get(&pin_id).await else {
            return Err(CoreError::Unauthorized(
                "Plex login PIN is unknown or expired".into(),
            ));
        };
        if pending.is_device != expected_device {
            self.record_login_failure("plex", None, audit, "pin_flow_mismatch")
                .await;
            return Err(CoreError::Unauthorized(
                "Invalid or expired Plex login PIN".into(),
            ));
        }
        if !verify_poll_nonce(&pending.poll_nonce, poll_nonce) {
            self.record_login_failure("plex", None, audit, "pin_nonce_mismatch")
                .await;
            return Err(CoreError::Unauthorized(
                "Missing or mismatched Plex PIN cookie".into(),
            ));
        }
        let Some(auth_token) = poll_plex_pin(
            &self.http,
            &pending.api_base_url,
            &pending.client_identifier,
            pin_id,
            &pending.code,
        )
        .await?
        else {
            return Ok(None);
        };

        // Atomically consume the authorized PIN so concurrent polls cannot mint duplicate sessions.
        if self.plex_pins.remove(&pin_id).await.is_none() {
            return Err(CoreError::Unauthorized(
                "Plex login PIN has already been consumed or expired".into(),
            ));
        }

        if let Err((reason, err)) = verify_plex_server_access(
            &self.http,
            &pending.api_base_url,
            &pending.client_identifier,
            auth_token.expose_secret(),
            cfg.plex.require_server_access,
            &cfg.plex.allowed_machine_ids,
        )
        .await
        {
            self.record_login_failure("plex", None, audit, reason)
                .await;
            return Err(err);
        }

        let plex_user = match fetch_plex_user(
            &self.http,
            &pending.api_base_url,
            &pending.client_identifier,
            auth_token.expose_secret(),
        )
        .await
        {
            Ok(user) => user,
            Err(err) => {
                if matches!(err, CoreError::Unauthorized(_)) {
                    self.record_login_failure("plex", None, audit, "user_endpoint_rejected")
                        .await;
                }
                return Err(err);
            }
        };

        let subject = plex_user.id.to_string();
        let username = non_empty_trimmed(plex_user.username.as_deref())
            .or_else(|| non_empty_trimmed(plex_user.title.as_deref()))
            .map(str::to_string)
            .unwrap_or_else(|| format!("plex_{}", plex_user.id));

        // `resolve_or_provision_identity` rejects disabled users BEFORE returning, so we never
        // persist a fresh X-Plex-Token for a disabled account (MED-2).
        let user_id = self
            .resolve_or_provision_identity(IdentityResolutionInput {
                provider: "plex",
                provider_issuer: "",
                subject: &subject,
                username_hint: &username,
                email: non_empty_trimmed(plex_user.email.as_deref()),
                auto_provision: cfg.plex.auto_provision,
                roles: ResolvedRoles::default_only(&cfg.plex.default_role),
                audit,
            })
            .await?;

        // Persist the user's encrypted X-Plex-Token for Plex Discover Watchlist sync.
        self.persist_plex_token_for_identity(
            user_id,
            &subject,
            &username,
            non_empty_trimmed(plex_user.email.as_deref()),
            &auth_token,
        )
        .await?;

        Ok(Some((user_id, subject)))
    }

    async fn persist_plex_token_for_identity(
        &self,
        user_id: UserId,
        subject: &str,
        username: &str,
        email: Option<&str>,
        auth_token: &SecretString,
    ) -> Result<(), CoreError> {
        let uid_str = user_id.to_string();
        let subject_owned = subject.to_string();
        let username_owned = username.to_string();
        let email_owned = email.map(str::to_string);
        let auth_token_owned = auth_token.clone();
        let secret_key = self.secret_key.clone();

        self.db
            .write_tx(|tx| {
                let uid_str = uid_str.clone();
                let subject_owned = subject_owned.clone();
                let username_owned = username_owned.clone();
                let email_owned = email_owned.clone();
                let auth_token_owned = auth_token_owned.clone();
                let secret_key = secret_key.clone();
                Box::pin(async move {
                    if let Some(u) = users::Entity::find_by_id(&uid_str).one(tx).await?
                        && u.disabled
                    {
                        return Err(CoreError::Unauthorized("Account is disabled".into()));
                    }
                    let Some(ident) = user_identities::Entity::find()
                        .filter(user_identities::Column::UserId.eq(&uid_str))
                        .filter(user_identities::Column::Provider.eq("plex"))
                        .filter(user_identities::Column::ProviderIssuer.eq(""))
                        .filter(user_identities::Column::ProviderSubject.eq(&subject_owned))
                        .one(tx)
                        .await?
                    else {
                        return Ok::<(), CoreError>(());
                    };

                    let now = Utc::now().fixed_offset();
                    let aad = plex_identity_token_aad(ident.id);
                    let enc = secret_key
                        .encrypt_with_aad(auth_token_owned.expose_secret(), aad.as_bytes())
                        .map_err(CoreError::Internal)?;
                    let meta = build_plex_metadata_json(
                        ident.metadata_json.as_deref(),
                        Some(&username_owned),
                        email_owned.as_deref(),
                        false,
                    );
                    let mut active: user_identities::ActiveModel = ident.into();
                    active.metadata_json = Set(meta);
                    active.access_token_enc = Set(Some(enc));
                    active.token_updated_at = Set(Some(now));
                    active.updated_at = Set(now);
                    active.update(tx).await?;
                    Ok(())
                })
            })
            .await
    }

    /// Returns the authenticated user's current Plex account & watchlist link status (`ReadDb`).
    pub async fn get_user_plex_link_status(
        &self,
        user_id: UserId,
    ) -> Result<PlexAccountLinkStatus, CoreError> {
        let conn = self.db.read().conn();
        let uid_str = user_id.to_string();

        let user_row = users::Entity::find_by_id(&uid_str).one(conn).await?;
        let identities = user_identities::Entity::find()
            .filter(user_identities::Column::UserId.eq(&uid_str))
            .all(conn)
            .await?;

        let plex_ident = identities.iter().find(|i| i.provider == "plex");
        let policy =
            load_auth_login_policy_tx(conn, self.auth.env_trusted_proxies_configured()).await?;
        let can_remove_identity = match (&user_row, plex_ident) {
            (Some(u), Some(ident)) => {
                user_has_usable_login_tx(conn, u, &policy, Some(ident.id)).await?
            }
            (Some(u), None) => user_has_usable_login_tx(conn, u, &policy, None).await?,
            (None, _) => false,
        };

        let mut last_synced_at: Option<chrono::DateTime<Utc>> = None;
        for hook in &self.identity_hooks {
            if let Some(ts) = hook.last_synced_at_conn(conn, user_id, "plex").await? {
                last_synced_at = Some(match last_synced_at {
                    Some(prev) if prev >= ts => prev,
                    _ => ts,
                });
            }
        }

        match plex_ident {
            Some(ident) => {
                let (plex_username, plex_email, token_stale) =
                    parse_plex_metadata(ident.metadata_json.as_deref());
                let has_token = ident
                    .access_token_enc
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty());
                Ok(PlexAccountLinkStatus {
                    linked: true,
                    has_token,
                    token_stale,
                    plex_username,
                    plex_email,
                    token_updated_at: ident.token_updated_at.map(|dt| dt.with_timezone(&Utc)),
                    last_synced_at,
                    can_remove_identity,
                })
            }
            None => Ok(PlexAccountLinkStatus {
                linked: false,
                has_token: false,
                token_stale: false,
                plex_username: None,
                plex_email: None,
                token_updated_at: None,
                last_synced_at,
                can_remove_identity,
            }),
        }
    }

    /// Starts a Plex OAuth PIN flow to link a Plex account to an already authenticated user
    /// (works for Local, OIDC, Jellyfin, Forward-Auth, or reconnecting stale Plex tokens).
    pub async fn plex_link_start(
        &self,
        user_id: UserId,
    ) -> Result<PlexLoginPinResponse, CoreError> {
        let base = self.plex_api_base.clone();
        let client_identifier = self.instance_client_id().await?;
        let pin = create_plex_pin(&self.http, &base, &client_identifier).await?;

        self.plex_link_pins
            .insert(
                pin.id,
                PendingPlexLinkPin {
                    user_id,
                    code: pin.code.clone(),
                    client_identifier,
                    api_base_url: base,
                },
            )
            .await;

        Ok(PlexLoginPinResponse {
            pin_id: pin.id,
            code: pin.code,
            auth_url: pin.auth_url,
            poll_nonce: None,
        })
    }

    /// Polls a pending account-link Plex PIN and stores the encrypted `X-Plex-Token` on the
    /// user's `user_identities` row once authorized.
    ///
    /// Security invariants (FED-02):
    /// - Reconnecting an existing Plex link MUST match the existing `provider_subject` (prevents
    ///   silently swapping a linked Plex identity without an explicit unlink).
    /// - When Plex login is enabled, enforces `require_server_access` / `allowed_machine_ids`.
    pub async fn plex_link_poll(
        &self,
        user_id: UserId,
        pin_id: i64,
        audit: AuditContext,
    ) -> Result<PlexAccountLinkPollResponse, CoreError> {
        let Some(pending) = self.plex_link_pins.get(&pin_id).await else {
            return Err(CoreError::Unauthorized(
                "Plex link PIN is unknown or expired".into(),
            ));
        };
        if pending.user_id != user_id {
            return Err(CoreError::Forbidden(
                "Plex link PIN belongs to another user".into(),
            ));
        }

        let Some(auth_token) = poll_plex_pin(
            &self.http,
            &pending.api_base_url,
            &pending.client_identifier,
            pin_id,
            &pending.code,
        )
        .await?
        else {
            return Ok(PlexAccountLinkPollResponse {
                authorized: false,
                status: None,
            });
        };

        if self.plex_link_pins.remove(&pin_id).await.is_none() {
            return Err(CoreError::Unauthorized(
                "Plex link PIN has already been consumed or expired".into(),
            ));
        }

        let cfg = self.settings.get_auth_public().await?;
        if cfg.plex.enabled
            && let Err((_, err)) = verify_plex_server_access(
                &self.http,
                &pending.api_base_url,
                &pending.client_identifier,
                auth_token.expose_secret(),
                cfg.plex.require_server_access,
                &cfg.plex.allowed_machine_ids,
            )
            .await
        {
            return Err(err);
        }

        let plex_user = fetch_plex_user(
            &self.http,
            &pending.api_base_url,
            &pending.client_identifier,
            auth_token.expose_secret(),
        )
        .await?;

        let subject = validate_subject(&plex_user.id.to_string(), "subject")?;
        let plex_username = non_empty_trimmed(plex_user.username.as_deref())
            .or_else(|| non_empty_trimmed(plex_user.title.as_deref()))
            .map(str::to_string)
            .unwrap_or_else(|| format!("plex_{}", plex_user.id));
        let plex_email = non_empty_trimmed(plex_user.email.as_deref()).map(str::to_string);

        let uid_str = user_id.to_string();
        let secret_key = self.secret_key.clone();
        self.db
            .write_tx(|tx| {
                let uid_str = uid_str.clone();
                let subject = subject.clone();
                let plex_username = plex_username.clone();
                let plex_email = plex_email.clone();
                let auth_token = auth_token.clone();
                let secret_key = secret_key.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    let user_row = users::Entity::find_by_id(&uid_str)
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("User {user_id} not found")))?;
                    if user_row.disabled {
                        return Err(CoreError::Forbidden("Account is disabled".into()));
                    }
                    if let Some(owner) = user_identities::Entity::find()
                        .filter(user_identities::Column::Provider.eq("plex"))
                        .filter(user_identities::Column::ProviderIssuer.eq(""))
                        .filter(user_identities::Column::ProviderSubject.eq(&subject))
                        .one(tx)
                        .await?
                        && owner.user_id != uid_str
                    {
                        return Err(CoreError::Conflict(
                            "This Plex account is already linked to another Marquee user".into(),
                        ));
                    }

                    let now = Utc::now().fixed_offset();
                    let existing_for_user = user_identities::Entity::find()
                        .filter(user_identities::Column::UserId.eq(&uid_str))
                        .filter(user_identities::Column::Provider.eq("plex"))
                        .filter(user_identities::Column::ProviderIssuer.eq(""))
                        .one(tx)
                        .await?;

                    if let Some(ident) = existing_for_user {
                        // Never silently swap a linked Plex identity to a different Plex user (FED-02).
                        if ident.provider_subject != subject {
                            return Err(CoreError::Conflict(
                                "This account is already linked to a different Plex user. Unlink your current Plex account before linking a new one."
                                    .into(),
                            ));
                        }
                        let aad = plex_identity_token_aad(ident.id);
                        let enc = secret_key
                            .encrypt_with_aad(auth_token.expose_secret(), aad.as_bytes())
                            .map_err(CoreError::Internal)?;
                        let meta = build_plex_metadata_json(
                            ident.metadata_json.as_deref(),
                            Some(&plex_username),
                            plex_email.as_deref(),
                            false,
                        );
                        let mut active: user_identities::ActiveModel = ident.into();
                        active.metadata_json = Set(meta);
                        active.access_token_enc = Set(Some(enc));
                        active.token_updated_at = Set(Some(now));
                        active.updated_at = Set(now);
                        active.update(tx).await?;
                    } else {
                        let meta = build_plex_metadata_json(
                            None,
                            Some(&plex_username),
                            plex_email.as_deref(),
                            false,
                        );
                        let inserted = user_identities::ActiveModel {
                            user_id: Set(uid_str.clone()),
                            provider: Set("plex".to_string()),
                            provider_issuer: Set(String::new()),
                            provider_subject: Set(subject.clone()),
                            metadata_json: Set(meta),
                            access_token_enc: Set(None),
                            token_updated_at: Set(None),
                            created_at: Set(now),
                            updated_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await
                        .map_err(|e| {
                            if is_unique_violation(&e) {
                                CoreError::Conflict(
                                    "This Plex account is already linked to another Marquee user"
                                        .into(),
                                )
                            } else {
                                CoreError::from(e)
                            }
                        })?;

                        let aad = plex_identity_token_aad(inserted.id);
                        let enc = secret_key
                            .encrypt_with_aad(auth_token.expose_secret(), aad.as_bytes())
                            .map_err(CoreError::Internal)?;
                        let mut active: user_identities::ActiveModel = inserted.into();
                        active.access_token_enc = Set(Some(enc));
                        active.token_updated_at = Set(Some(now));
                        active.update(tx).await?;
                    }

                    record_audit_tx(
                        tx,
                        Some(&uid_str),
                        "account.plex_linked",
                        Some("plex"),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(serde_json::json!({
                            "plex_subject": subject,
                            "plex_username": plex_username,
                        })),
                    )
                    .await?;

                    Ok::<(), CoreError>(())
                })
            })
            .await?;

        let status = self.get_user_plex_link_status(user_id).await?;
        Ok(PlexAccountLinkPollResponse {
            authorized: true,
            status: Some(status),
        })
    }

    /// Unlinks the user's Plex account (or clears their stored Watchlist token if Plex is their
    /// sole usable login method so they cannot lock themselves out) and triggers synced Plex
    /// watchlist cleanup via `IdentityLifecycleHook`s (FED-01, IAM-11).
    pub async fn unlink_plex_account(
        &self,
        user_id: UserId,
        audit: AuditContext,
    ) -> Result<bool, CoreError> {
        let uid_str = user_id.to_string();
        let hooks = self.identity_hooks.clone();
        let env_proxy = self.auth.env_trusted_proxies_configured();
        let (changed, identity_removed) = self
            .db
            .write_tx_retry(|tx| {
                let uid_str = uid_str.clone();
                let hooks = hooks.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    // Canonical PG lock order: Admin role -> target user before lockout checks.
                    let _ = lock_admin_role_tx(tx).await?;
                    lock_users_sorted_tx(tx, &[user_id]).await?;

                    let user_row = users::Entity::find_by_id(&uid_str).one(tx).await?;
                    let identities = user_identities::Entity::find()
                        .filter(user_identities::Column::UserId.eq(&uid_str))
                        .all(tx)
                        .await?;

                    let Some(plex_ident) = identities.iter().find(|i| i.provider == "plex").cloned()
                    else {
                        return Ok::<(bool, bool), CoreError>((false, false));
                    };

                    let policy = load_auth_login_policy_tx(tx, env_proxy).await?;
                    let can_remove_identity = match &user_row {
                        Some(u) => {
                            user_has_usable_login_tx(tx, u, &policy, Some(plex_ident.id)).await?
                        }
                        None => false,
                    };
                    let subject = plex_ident.provider_subject.clone();

                    if can_remove_identity {
                        user_identities::Entity::delete_by_id(plex_ident.id)
                            .exec(tx)
                            .await?;
                        // Revoke any sessions minted via Plex now that the Plex identity is gone.
                        sessions::Entity::delete_many()
                            .filter(sessions::Column::UserId.eq(&uid_str))
                            .filter(sessions::Column::AuthProvider.eq("plex"))
                            .exec(tx)
                            .await?;
                    } else {
                        // Clearing token only preserves the login identity row (cannot cause lockout).
                        let now = Utc::now().fixed_offset();
                        let meta = build_plex_metadata_json(
                            plex_ident.metadata_json.as_deref(),
                            None,
                            None,
                            false,
                        );
                        let mut active: user_identities::ActiveModel = plex_ident.into();
                        active.metadata_json = Set(meta);
                        active.access_token_enc = Set(None);
                        active.token_updated_at = Set(None);
                        active.updated_at = Set(now);
                        active.update(tx).await?;
                    }
                    for hook in &hooks {
                        hook.on_identity_unlinked_tx(tx, user_id, "plex").await?;
                    }
                    record_audit_tx(
                        tx,
                        Some(&uid_str),
                        "account.plex_unlinked",
                        Some("plex"),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(serde_json::json!({ "plex_subject": subject, "identity_removed": can_remove_identity })),
                    )
                    .await?;
                    Ok((true, can_remove_identity))
                })
            })
            .await?;

        if identity_removed {
            self.auth.sessions().invalidate_user(user_id).await;
        }
        if changed {
            for hook in &self.identity_hooks {
                hook.after_identity_changed(&[user_id], "plex").await;
            }
        }
        Ok(changed)
    }
}
