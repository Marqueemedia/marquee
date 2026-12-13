use serde::Deserialize;

use marquee_integrations::http::{
    DEFAULT_MAX_RESPONSE_BYTES, read_limited_json, redact_urls_in_text, reject_cloud_metadata_url,
};

use crate::auth::AuditContext;
use crate::error::CoreError;

use super::identity::{IdentityResolutionInput, ResolvedRoles};
use super::{
    ExternalAuthService, PlexLoginPinResponse, PlexLoginPollResponse, non_empty_trimmed,
};

#[derive(Clone)]
pub(super) struct PendingPlexLoginPin {
    code: String,
    client_identifier: String,
    api_base_url: String,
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
struct PlexUser {
    id: i64,
    username: Option<String>,
    title: Option<String>,
    email: Option<String>,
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

impl ExternalAuthService {
    pub async fn plex_start(&self) -> Result<PlexLoginPinResponse, CoreError> {
        let cfg = self.settings.get_auth().await?.settings;
        if !cfg.plex.enabled {
            return Err(CoreError::Forbidden(
                "Plex authentication is disabled".into(),
            ));
        }
        let base = self.plex_api_base.clone();
        reject_cloud_metadata_url(&base).map_err(|e| CoreError::External(e.to_string()))?;

        let client_identifier = self.instance_client_id().await?;
        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await
            .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;

        let url = format!("{base}/api/v2/pins?strong=true");
        let res = with_plex_headers(client.post(&url), &client_identifier, None)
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

        self.plex_pins
            .insert(
                pin.id,
                PendingPlexLoginPin {
                    code: pin.code.clone(),
                    client_identifier: client_identifier.clone(),
                    api_base_url: base,
                },
            )
            .await;

        let mut qs = url::form_urlencoded::Serializer::new(String::new());
        qs.append_pair("clientID", &client_identifier)
            .append_pair("code", &pin.code)
            .append_pair("context[device][product]", "Marquee");
        let auth_url = format!("https://app.plex.tv/auth#?{}", qs.finish());

        Ok(PlexLoginPinResponse {
            pin_id: pin.id,
            code: pin.code,
            auth_url,
        })
    }

    pub async fn plex_poll(
        &self,
        pin_id: i64,
        audit: AuditContext,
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
        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await
            .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;

        let pin_url = format!("{}/api/v2/pins/{pin_id}", pending.api_base_url);
        let res = with_plex_headers(
            client
                .get(&pin_url)
                .query(&[("code", pending.code.as_str())]),
            &pending.client_identifier,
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

        let Some(auth_token) = non_empty_trimmed(poll.auth_token.as_deref()).map(str::to_string)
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

        let allowed_machine_ids: Vec<&str> = cfg
            .plex
            .allowed_machine_ids
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();

        if cfg.plex.require_server_access || !allowed_machine_ids.is_empty() {
            let resources_url = format!(
                "{}/api/v2/resources?includeHttps=1&includeRelay=1",
                pending.api_base_url
            );
            let rres = with_plex_headers(
                client.get(&resources_url),
                &pending.client_identifier,
                Some(&auth_token),
            )
            .send()
            .await
            .map_err(|e| {
                CoreError::External(format!(
                    "Plex resources lookup failed: {}",
                    e.without_url()
                ))
            })?;
            if !rres.status().is_success() {
                self.record_login_failure("plex", None, &audit, "resources_lookup_failed")
                    .await;
                return Err(CoreError::Forbidden(format!(
                    "Unable to verify Plex server access (HTTP {})",
                    rres.status()
                )));
            }
            let resources: Vec<PlexResource> =
                read_limited_json(rres, DEFAULT_MAX_RESPONSE_BYTES)
                    .await
                    .map_err(|e| CoreError::External(format!("Invalid Plex resources JSON: {e}")))?;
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

            if !allowed_machine_ids.is_empty() {
                let allowed = allowed_machine_ids.iter().any(|target| {
                    server_ids
                        .iter()
                        .any(|sid| sid.eq_ignore_ascii_case(target))
                });
                if !allowed {
                    self.record_login_failure("plex", None, &audit, "server_not_allowed")
                        .await;
                    return Err(CoreError::Forbidden(
                        "Plex account does not have access to an allowed Plex server".into(),
                    ));
                }
            } else if server_ids.is_empty() {
                self.record_login_failure("plex", None, &audit, "no_server_access")
                    .await;
                return Err(CoreError::Forbidden(
                    "Plex account does not have access to any Plex server".into(),
                ));
            }
        }

        let user_url = format!("{}/api/v2/user", pending.api_base_url);
        let ures = with_plex_headers(
            client.get(&user_url),
            &pending.client_identifier,
            Some(&auth_token),
        )
        .send()
        .await
        .map_err(|e| {
            CoreError::External(format!("Plex user lookup failed: {}", e.without_url()))
        })?;
        if !ures.status().is_success() {
            self.record_login_failure("plex", None, &audit, "user_endpoint_rejected")
                .await;
            return Err(CoreError::Unauthorized(format!(
                "Plex user endpoint returned HTTP {}",
                ures.status()
            )));
        }
        let plex_user: PlexUser = read_limited_json(ures, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| CoreError::External(format!("Invalid Plex user JSON: {e}")))?;

        let username = non_empty_trimmed(plex_user.username.as_deref())
            .or_else(|| non_empty_trimmed(plex_user.title.as_deref()))
            .map(str::to_string)
            .unwrap_or_else(|| format!("plex_{}", plex_user.id));

        let user_id = self
            .resolve_or_provision_identity(IdentityResolutionInput {
                provider: "plex",
                subject: &plex_user.id.to_string(),
                username_hint: &username,
                email: non_empty_trimmed(plex_user.email.as_deref()),
                auto_provision: cfg.plex.auto_provision,
                roles: ResolvedRoles::default_only(&cfg.plex.default_role),
                audit: &audit,
            })
            .await?;

        let (principal, session_token) = self
            .auth
            .issue_session_for_user(
                user_id,
                "plex",
                audit.ip_address,
                audit.user_agent,
                Some(cfg.session_lifetime_days),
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
}
