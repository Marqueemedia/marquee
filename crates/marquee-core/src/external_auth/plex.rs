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
use serde::Deserialize;
use serde_json::{Map, Value};

use marquee_db::entities::{sessions, user_identities, users};
use marquee_domain::UserId;
use marquee_integrations::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, read_limited_json, redact_urls_in_text,
    reject_cloud_metadata_url,
};

use crate::auth::{
    AuditContext, load_auth_login_policy_tx, record_audit_tx, user_has_usable_login_tx,
};
use crate::error::{CoreError, is_unique_violation};

use super::identity::{IdentityResolutionInput, ResolvedRoles, validate_subject};
use super::{
    ExternalAuthService, PlexAccountLinkPollResponse, PlexAccountLinkStatus, PlexLoginPinResponse,
    PlexLoginPollResponse, non_empty_trimmed, plex_identity_token_aad,
};

#[derive(Clone)]
pub(super) struct PendingPlexLoginPin {
    code: String,
    client_identifier: String,
    api_base_url: String,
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
    let mut map: Map<String, Value> = existing
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    if let Some(u) = non_empty_trimmed(username) {
        map.insert("username".to_string(), Value::String(u.to_string()));
    }
    if let Some(em) = non_empty_trimmed(email) {
        map.insert("email".to_string(), Value::String(em.to_string()));
    }
    if token_stale {
        map.insert("token_stale".to_string(), Value::Bool(true));
    } else {
        map.remove("token_stale");
    }
    if map.is_empty() {
        None
    } else {
        serde_json::to_string(&Value::Object(map)).ok()
    }
}

fn parse_plex_metadata(raw: Option<&str>) -> (Option<String>, Option<String>, bool) {
    let Some(val) = raw.and_then(|s| serde_json::from_str::<Value>(s).ok()) else {
        return (None, None, false);
    };
    let username = val
        .get("username")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let email = val
        .get("email")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let token_stale = val
        .get("token_stale")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    (username, email, token_stale)
}

#[derive(Deserialize)]
struct PlexPinResponseBody {
    id: i64,
    code: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlexPinPollBody {
    auth_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlexResource {
    client_identifier: String,
    #[serde(default)]
    provides: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct PlexUserProfile {
    pub(crate) id: i64,
    pub(crate) username: Option<String>,
    pub(crate) title: Option<String>,
    pub(crate) email: Option<String>,
}

pub(crate) struct PlexPinCreated {
    pub(crate) id: i64,
    pub(crate) code: String,
    pub(crate) auth_url: String,
}

fn with_plex_headers(
    req: reqwest::RequestBuilder,
    client_identifier: &str,
    auth_token: Option<&str>,
) -> reqwest::RequestBuilder {
    let req = req
        .header("Accept", "application/json")
        .header("X-Plex-Product", "Marquee")
        .header("X-Plex-Version", env!("CARGO_PKG_VERSION"))
        .header("X-Plex-Client-Identifier", client_identifier);
    match auth_token {
        Some(tok) => req.header("X-Plex-Token", tok),
        None => req,
    }
}

/// Creates a strong Plex OAuth PIN and returns the PIN metadata + `app.plex.tv` auth URL.
/// Shared across Plex login, account linking, and Plex invite redemption.
pub(crate) async fn create_plex_pin(
    http: &HttpClientFactory,
    base_url: &str,
    client_identifier: &str,
) -> Result<PlexPinCreated, CoreError> {
    reject_cloud_metadata_url(base_url).map_err(|e| CoreError::External(e.to_string()))?;
    let client = http
        .get_or_build_no_redirects(false, None)
        .await
        .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;

    let url = format!("{base_url}/api/v2/pins?strong=true");
    let res = with_plex_headers(client.post(&url), client_identifier, None)
        .send()
        .await
        .map_err(|e| {
            CoreError::External(format!("Plex PIN request failed: {}", e.without_url()))
        })?;
    if !res.status().is_success() {
        return Err(CoreError::External(format!(
            "Plex PIN creation failed (HTTP {})",
            res.status()
        )));
    }
    let pin: PlexPinResponseBody = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .map_err(|e| CoreError::External(format!("Invalid Plex PIN JSON: {e}")))?;

    let mut qs = url::form_urlencoded::Serializer::new(String::new());
    qs.append_pair("clientID", client_identifier)
        .append_pair("code", &pin.code)
        .append_pair("context[device][product]", "Marquee");
    let auth_url = format!("https://app.plex.tv/auth#?{}", qs.finish());

    Ok(PlexPinCreated {
        id: pin.id,
        code: pin.code,
        auth_url,
    })
}

/// Polls a pending Plex OAuth PIN and returns `Some(auth_token)` once authorized.
pub(crate) async fn poll_plex_pin(
    http: &HttpClientFactory,
    base_url: &str,
    client_identifier: &str,
    pin_id: i64,
    code: &str,
) -> Result<Option<String>, CoreError> {
    let client = http
        .get_or_build_no_redirects(false, None)
        .await
        .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;

    let pin_url = format!("{base_url}/api/v2/pins/{pin_id}");
    let res = with_plex_headers(
        client.get(&pin_url).query(&[("code", code)]),
        client_identifier,
        None,
    )
    .send()
    .await
    .map_err(|e| CoreError::External(format!("Plex PIN poll failed: {}", e.without_url())))?;
    if !res.status().is_success() {
        return Err(CoreError::External(format!(
            "Plex PIN poll returned HTTP {}",
            res.status()
        )));
    }
    let poll: PlexPinPollBody = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .map_err(|e| CoreError::External(format!("Invalid Plex PIN poll JSON: {e}")))?;
    Ok(non_empty_trimmed(poll.auth_token.as_deref()).map(str::to_string))
}

/// Fetches the authenticated Plex account profile from `/api/v2/user`.
pub(crate) async fn fetch_plex_user(
    http: &HttpClientFactory,
    base_url: &str,
    client_identifier: &str,
    auth_token: &str,
) -> Result<PlexUserProfile, CoreError> {
    let client = http
        .get_or_build_no_redirects(false, None)
        .await
        .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;

    let user_url = format!("{base_url}/api/v2/user");
    let ures = with_plex_headers(client.get(&user_url), client_identifier, Some(auth_token))
        .send()
        .await
        .map_err(|e| {
            CoreError::External(format!("Plex user lookup failed: {}", e.without_url()))
        })?;
    if !ures.status().is_success() {
        return Err(CoreError::Unauthorized(format!(
            "Plex user endpoint returned HTTP {}",
            ures.status()
        )));
    }
    read_limited_json(ures, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .map_err(|e| CoreError::External(format!("Invalid Plex user JSON: {e}")))
}

/// Verifies that the Plex token has access to at least one configured allowed Plex server
/// (shared across Plex login, Plex account linking when Plex auth is enabled, and Plex invite
/// redemption). Fails closed when `require_server_access == true` and `allowed_machine_ids` is
/// empty (FED-05).
pub(crate) async fn verify_plex_server_access(
    http: &HttpClientFactory,
    base_url: &str,
    client_identifier: &str,
    auth_token: &str,
    require_server_access: bool,
    raw_allowed_machine_ids: &[String],
) -> Result<(), (&'static str, CoreError)> {
    let allowed_machine_ids: Vec<&str> = raw_allowed_machine_ids
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();

    if !require_server_access && allowed_machine_ids.is_empty() {
        return Ok(());
    }

    // Fail closed when require_server_access is enabled without any configured server ID (FED-05).
    if require_server_access && allowed_machine_ids.is_empty() {
        return Err((
            "no_allowed_servers_configured",
            CoreError::Forbidden(
                "Plex server access verification requires at least one allowed Plex server to be configured in Auth Settings"
                    .into(),
            ),
        ));
    }

    let client = http
        .get_or_build_no_redirects(false, None)
        .await
        .map_err(|e| {
            (
                "http_client_error",
                CoreError::External(redact_urls_in_text(&e.to_string())),
            )
        })?;

    let resources_url = format!("{base_url}/api/v2/resources?includeHttps=1&includeRelay=1");
    let rres = with_plex_headers(client.get(&resources_url), client_identifier, Some(auth_token))
        .send()
        .await
        .map_err(|e| {
            (
                "resources_lookup_failed",
                CoreError::External(format!("Plex resources lookup failed: {}", e.without_url())),
            )
        })?;
    if !rres.status().is_success() {
        return Err((
            "resources_lookup_failed",
            CoreError::Forbidden(format!(
                "Unable to verify Plex server access (HTTP {})",
                rres.status()
            )),
        ));
    }
    let resources: Vec<PlexResource> = read_limited_json(rres, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .map_err(|e| {
            (
                "resources_lookup_failed",
                CoreError::External(format!("Invalid Plex resources JSON: {e}")),
            )
        })?;
    let server_ids: Vec<&str> = resources
        .iter()
        .filter(|r| {
            r.provides
                .as_deref()
                .unwrap_or("")
                .split(',')
                .any(|p| p.trim().eq_ignore_ascii_case("server"))
        })
        .map(|r| r.client_identifier.trim())
        .filter(|s| !s.is_empty())
        .collect();

    let allowed = allowed_machine_ids.iter().any(|target| {
        server_ids
            .iter()
            .any(|sid| sid.eq_ignore_ascii_case(target))
    });
    if !allowed {
        return Err((
            "server_not_allowed",
            CoreError::Forbidden(
                "Plex account does not have access to an allowed Plex server".into(),
            ),
        ));
    }
    Ok(())
}

impl ExternalAuthService {
    pub async fn plex_start(&self) -> Result<PlexLoginPinResponse, CoreError> {
        let cfg = self.settings.get_auth().await?.settings;
        if !cfg.plex.enabled {
            return Err(CoreError::Forbidden(
                "Plex authentication is disabled".into(),
            ));
        }
        let base = self.plex_api_base.clone();
        let client_identifier = self.instance_client_id().await?;
        let pin = create_plex_pin(&self.http, &base, &client_identifier).await?;

        self.plex_pins
            .insert(
                pin.id,
                PendingPlexLoginPin {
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
        })
    }

    pub async fn plex_poll(
        &self,
        pin_id: i64,
        audit: AuditContext,
    ) -> Result<(PlexLoginPollResponse, Option<String>), CoreError> {
        self.plex_poll_with_prev(pin_id, audit, None).await
    }

    pub async fn plex_poll_with_prev(
        &self,
        pin_id: i64,
        audit: AuditContext,
        previous_session_token: Option<&str>,
    ) -> Result<(PlexLoginPollResponse, Option<String>), CoreError> {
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
        let Some(auth_token) = poll_plex_pin(
            &self.http,
            &pending.api_base_url,
            &pending.client_identifier,
            pin_id,
            &pending.code,
        )
        .await?
        else {
            return Ok((
                PlexLoginPollResponse {
                    authorized: false,
                    principal: None,
                },
                None,
            ));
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
            &auth_token,
            cfg.plex.require_server_access,
            &cfg.plex.allowed_machine_ids,
        )
        .await
        {
            self.record_login_failure("plex", None, &audit, reason)
                .await;
            return Err(err);
        }

        let plex_user = match fetch_plex_user(
            &self.http,
            &pending.api_base_url,
            &pending.client_identifier,
            &auth_token,
        )
        .await
        {
            Ok(user) => user,
            Err(err) => {
                if matches!(err, CoreError::Unauthorized(_)) {
                    self.record_login_failure("plex", None, &audit, "user_endpoint_rejected")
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
                audit: &audit,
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

    async fn persist_plex_token_for_identity(
        &self,
        user_id: UserId,
        subject: &str,
        username: &str,
        email: Option<&str>,
        auth_token: &str,
    ) -> Result<(), CoreError> {
        let uid_str = user_id.to_string();
        let subject_owned = subject.to_string();
        let username_owned = username.to_string();
        let email_owned = email.map(str::to_string);
        let auth_token_owned = auth_token.to_string();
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
                        .encrypt_with_aad(&auth_token_owned, aad.as_bytes())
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
        let policy = load_auth_login_policy_tx(conn).await?;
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

        let cfg = self.settings.get_auth().await?.settings;
        if cfg.plex.enabled
            && let Err((_, err)) = verify_plex_server_access(
                &self.http,
                &pending.api_base_url,
                &pending.client_identifier,
                &auth_token,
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
            &auth_token,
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
                    if let Some(u) = users::Entity::find_by_id(&uid_str).one(tx).await?
                        && u.disabled
                    {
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
                            .encrypt_with_aad(&auth_token, aad.as_bytes())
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
                            .encrypt_with_aad(&auth_token, aad.as_bytes())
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
        let (changed, identity_removed) = self
            .db
            .write_tx(|tx| {
                let uid_str = uid_str.clone();
                let hooks = hooks.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    let user_row = users::Entity::find_by_id(&uid_str).one(tx).await?;
                    let identities = user_identities::Entity::find()
                        .filter(user_identities::Column::UserId.eq(&uid_str))
                        .all(tx)
                        .await?;

                    let Some(plex_ident) = identities.iter().find(|i| i.provider == "plex").cloned()
                    else {
                        return Ok::<(bool, bool), CoreError>((false, false));
                    };

                    let policy = load_auth_login_policy_tx(tx).await?;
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
                        Some(serde_json::json!({
                            "plex_subject": subject,
                            "identity_removed": can_remove_identity,
                        })),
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
