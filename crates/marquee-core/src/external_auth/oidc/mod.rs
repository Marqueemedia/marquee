//! OpenID Connect (OIDC) Authorization Code + PKCE login and validated discovery.
//!
//! Owns `PendingOidcState`, `oidc_start`, `oidc_callback`, `test_oidc_discovery`, and discovery
//! document validation.
//! Does *not* own JWKS caching or JWS signature verification (`external_auth::oidc::jwt`) or
//! identity/role persistence (`external_auth::identity`).
//! Invariants: requires non-empty `doc.issuer` matching configured issuer; caches discovery only
//! after validation succeeds and `!bypass_cache`; blocks public-to-private back-channel SSRF;
//! fails closed when `userinfo` fails and configured `group_claim` is absent from `id_token`.

mod jwt;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use url::Url;

use marquee_integrations::auth_providers::{
    OidcDiscoveryDoc, OidcHttpError, OidcTokenAuthMethod, OidcTokenExchangeRequest,
};
use marquee_integrations::http::{reject_cloud_metadata_url, validate_public_backchannel_url};

use crate::auth::{AuditContext, AuthPrincipal};
use crate::crypto::generate_opaque_token;
use crate::error::CoreError;

use super::identity::{IdentityResolutionInput, extract_claim_groups, resolve_mapped_roles};
use super::{
    ExternalAuthService, OidcDiscoveryTestResult, OidcStartResponse, non_empty_trimmed,
    normalize_provider_issuer,
};
use self::jwt::OidcClaims;

pub const MOBILE_OIDC_REDIRECT_URI: &str = "marquee://auth/oidc/callback";

#[derive(Clone)]
pub(in super::super) struct PendingOidcState {
    code_verifier: SecretString,
    nonce: String,
    handshake_nonce: Option<String>,
    redirect_uri: String,
    client_id: String,
    expected_issuer: String,
    token_endpoint: String,
    token_auth_method: OidcTokenAuthMethod,
    userinfo_endpoint: Option<String>,
    jwks_uri: String,
    allow_insecure_tls: bool,
    issuer_resolved_public: bool,
}

struct ValidatedOidcDiscovery {
    expected_issuer: String,
    authorization_endpoint: Url,
    token_endpoint: String,
    token_auth_method: OidcTokenAuthMethod,
    userinfo_endpoint: Option<String>,
    jwks_uri: String,
    issuer_resolved_public: bool,
}

fn resolve_expected_issuer(
    configured_issuer: &str,
    doc_issuer: Option<&str>,
) -> Result<String, CoreError> {
    let normalized_cfg = normalize_provider_issuer(configured_issuer);
    let raw_doc = non_empty_trimmed(doc_issuer).ok_or_else(|| {
        CoreError::External("OIDC discovery document is missing required 'issuer' field".into())
    })?;
    let normalized_doc = normalize_provider_issuer(raw_doc);
    if normalized_doc != normalized_cfg {
        return Err(CoreError::External(format!(
            "OIDC discovery issuer '{normalized_doc}' does not match configured issuer '{normalized_cfg}'"
        )));
    }
    Ok(raw_doc.to_string())
}

fn normalize_oidc_scopes(raw_scopes: &str) -> String {
    let mut parts: Vec<&str> = raw_scopes.split_whitespace().collect();
    if !parts.contains(&"openid") {
        parts.insert(0, "openid");
    }
    parts.join(" ")
}

fn is_empty_claim_value(val: &serde_json::Value) -> bool {
    match val {
        serde_json::Value::Null => true,
        serde_json::Value::String(s) => s.trim().is_empty(),
        serde_json::Value::Array(items) => items.is_empty(),
        _ => false,
    }
}

fn validate_redirect_uri(raw: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "OIDC redirect_uri is required and must not contain control characters",
            Some("redirect_uri"),
        ));
    }
    let parsed = Url::parse(trimmed).map_err(|e| {
        CoreError::validation(format!("Invalid OIDC redirect_uri: {e}"), Some("redirect_uri"))
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(CoreError::validation(
            "OIDC redirect_uri must use http:// or https://",
            Some("redirect_uri"),
        ));
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err(CoreError::validation(
            "OIDC redirect_uri must include a host",
            Some("redirect_uri"),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CoreError::validation(
            "OIDC redirect_uri must not contain embedded credentials",
            Some("redirect_uri"),
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_discovered_endpoint(
    raw: &str,
    field: &str,
    require_https: bool,
) -> Result<Url, CoreError> {
    let trimmed = raw.trim();
    reject_cloud_metadata_url(trimmed)
        .map_err(|e| CoreError::External(format!("Invalid OIDC {field}: {e}")))?;
    let parsed = Url::parse(trimmed)
        .map_err(|e| CoreError::External(format!("Invalid OIDC {field}: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(CoreError::External(format!(
            "OIDC {field} must use http:// or https://"
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CoreError::External(format!(
            "OIDC {field} must not contain embedded credentials"
        )));
    }
    if require_https && !parsed.scheme().eq_ignore_ascii_case("https") {
        return Err(CoreError::External(format!(
            "OIDC {field} must use https:// when issuer_url uses https://"
        )));
    }
    Ok(parsed)
}

fn validate_oidc_discovery_doc(
    validated_issuer: &str,
    doc: &OidcDiscoveryDoc,
) -> Result<ValidatedOidcDiscovery, CoreError> {
    let require_https = Url::parse(validated_issuer)
        .is_ok_and(|u| u.scheme().eq_ignore_ascii_case("https"));

    let authorization_endpoint = validate_discovered_endpoint(
        &doc.authorization_endpoint,
        "authorization_endpoint",
        require_https,
    )?;

    let expected_issuer = resolve_expected_issuer(validated_issuer, doc.issuer.as_deref())?;

    let token_endpoint =
        validate_discovered_endpoint(&doc.token_endpoint, "token_endpoint", require_https)?
            .to_string();

    let raw_jwks = non_empty_trimmed(doc.jwks_uri.as_deref()).ok_or_else(|| {
        CoreError::External(
            "OIDC discovery document missing jwks_uri required to verify id_token".into(),
        )
    })?;
    let jwks_uri =
        validate_discovered_endpoint(raw_jwks, "jwks_uri", require_https)?.to_string();

    let userinfo_endpoint = match non_empty_trimmed(doc.userinfo_endpoint.as_deref()) {
        Some(url) => Some(
            validate_discovered_endpoint(url, "userinfo_endpoint", require_https)?.to_string(),
        ),
        None => None,
    };

    let token_auth_method = doc.preferred_token_auth_method();
    Ok(ValidatedOidcDiscovery {
        expected_issuer,
        authorization_endpoint,
        token_endpoint,
        token_auth_method,
        userinfo_endpoint,
        jwks_uri,
        issuer_resolved_public: doc.issuer_resolved_public,
    })
}

async fn validate_oidc_discovery_backchannels(
    discovery: &ValidatedOidcDiscovery,
) -> Result<(), CoreError> {
    if !discovery.issuer_resolved_public {
        return Ok(());
    }
    for (field, raw_url) in [
        ("token_endpoint", Some(discovery.token_endpoint.as_str())),
        ("jwks_uri", Some(discovery.jwks_uri.as_str())),
        ("userinfo_endpoint", discovery.userinfo_endpoint.as_deref()),
    ] {
        let Some(ep_str) = raw_url else { continue };
        let parsed_ep = Url::parse(ep_str)
            .map_err(|e| CoreError::External(format!("Invalid OIDC {field}: {e}")))?;
        validate_public_backchannel_url(&parsed_ep)
            .await
            .map_err(|e| CoreError::External(format!("OIDC {field} blocked: {e}")))?;
    }
    Ok(())
}

impl ExternalAuthService {
    async fn fetch_oidc_discovery(
        &self,
        issuer_url: &str,
        allow_insecure_tls: bool,
        validation_field: &'static str,
        bypass_cache: bool,
    ) -> Result<ValidatedOidcDiscovery, CoreError> {
        let fetched = self
            .oidc_http
            .fetch_discovery(issuer_url, allow_insecure_tls, bypass_cache)
            .await
            .map_err(|e| match e {
                OidcHttpError::Validation(msg) => {
                    CoreError::validation(msg, Some(validation_field))
                }
                OidcHttpError::Unauthorized(msg) => CoreError::Unauthorized(msg),
                OidcHttpError::SsrfBlocked(msg)
                | OidcHttpError::HttpStatus { message: msg, .. }
                | OidcHttpError::External(msg) => CoreError::External(msg),
            })?;

        let discovery = validate_oidc_discovery_doc(&fetched.validated_issuer, &fetched.doc)?;
        if !fetched.from_cache {
            validate_oidc_discovery_backchannels(&discovery).await?;
            if !bypass_cache {
                self.oidc_http
                    .cache_validated_discovery(
                        &fetched.validated_issuer,
                        allow_insecure_tls,
                        fetched.doc,
                    )
                    .await;
            }
        }
        Ok(discovery)
    }

    pub async fn oidc_start(&self, redirect_uri: &str) -> Result<OidcStartResponse, CoreError> {
        let redirect_uri = validate_redirect_uri(redirect_uri)?;
        let (res, _) = self.oidc_start_inner(redirect_uri, None).await?;
        Ok(res)
    }

    /// Starts an OIDC Authorization Code + PKCE flow for native mobile apps using the strictly
    /// allowlisted `marquee://auth/oidc/callback` redirect URI and a JSON `handshake_nonce`
    /// instead of a browser cookie.
    pub async fn oidc_start_device(
        &self,
    ) -> Result<super::DeviceOidcStartResponse, CoreError> {
        let handshake_nonce = generate_opaque_token();
        let (res, returned_nonce) = self
            .oidc_start_inner(MOBILE_OIDC_REDIRECT_URI.to_string(), Some(handshake_nonce))
            .await?;
        Ok(super::DeviceOidcStartResponse {
            authorize_url: res.authorize_url,
            state: res.state,
            handshake_nonce: returned_nonce.unwrap_or_default(),
        })
    }

    async fn oidc_start_inner(
        &self,
        redirect_uri: String,
        handshake_nonce: Option<String>,
    ) -> Result<(OidcStartResponse, Option<String>), CoreError> {
        let cfg = self.settings.get_auth_public().await?;
        if !cfg.oidc.enabled {
            return Err(CoreError::Forbidden(
                "OIDC authentication is disabled".into(),
            ));
        }
        let client_id = cfg.oidc.client_id.trim();
        if cfg.oidc.issuer_url.trim().is_empty() || client_id.is_empty() {
            return Err(CoreError::validation(
                "OIDC issuer_url and client_id must be configured",
                Some("oidc"),
            ));
        }

        let discovery = self
            .fetch_oidc_discovery(
                &cfg.oidc.issuer_url,
                cfg.oidc.allow_insecure_tls,
                "oidc.issuer_url",
                false,
            )
            .await?;

        let state = generate_opaque_token();
        let nonce = generate_opaque_token();
        let code_verifier = generate_opaque_token();
        let challenge_hash = Sha256::digest(code_verifier.as_bytes());
        let code_challenge = URL_SAFE_NO_PAD.encode(challenge_hash);

        let scopes = normalize_oidc_scopes(&cfg.oidc.scopes);
        let mut auth_url = discovery.authorization_endpoint;
        auth_url
            .query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", client_id)
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("scope", &scopes)
            .append_pair("state", &state)
            .append_pair("nonce", &nonce)
            .append_pair("code_challenge", &code_challenge)
            .append_pair("code_challenge_method", "S256");

        self.oidc_states
            .insert(
                state.clone(),
                PendingOidcState {
                    code_verifier: SecretString::from(code_verifier),
                    nonce,
                    handshake_nonce: handshake_nonce.clone(),
                    redirect_uri,
                    client_id: client_id.to_string(),
                    expected_issuer: discovery.expected_issuer,
                    token_endpoint: discovery.token_endpoint,
                    token_auth_method: discovery.token_auth_method,
                    userinfo_endpoint: discovery.userinfo_endpoint,
                    jwks_uri: discovery.jwks_uri,
                    allow_insecure_tls: cfg.oidc.allow_insecure_tls,
                    issuer_resolved_public: discovery.issuer_resolved_public,
                },
            )
            .await;

        Ok((
            OidcStartResponse {
                authorize_url: auth_url.to_string(),
                state,
            },
            handshake_nonce,
        ))
    }

    pub async fn oidc_callback(
        &self,
        state: &str,
        code: &str,
        audit: AuditContext,
    ) -> Result<(AuthPrincipal, String), CoreError> {
        self.oidc_callback_with_prev(state, code, audit, None).await
    }

    pub async fn oidc_callback_device(
        &self,
        state: &str,
        handshake_nonce: &str,
        code: &str,
        meta: crate::auth::DeviceSessionMeta,
        audit: AuditContext,
    ) -> Result<(AuthPrincipal, crate::auth::DeviceSessionTokens), CoreError> {
        meta.validate()?;
        let Some(peek) = self.oidc_states.get(state).await else {
            self.record_login_failure("oidc", None, &audit, "invalid_or_expired_state")
                .await;
            return Err(CoreError::Unauthorized(
                "Invalid or expired OIDC state".into(),
            ));
        };
        let Some(ref expected_nonce) = peek.handshake_nonce else {
            self.record_login_failure("oidc", None, &audit, "not_device_oidc_state")
                .await;
            return Err(CoreError::Unauthorized(
                "Invalid OIDC device handshake".into(),
            ));
        };
        let supplied = handshake_nonce.trim();
        let matches: bool = !supplied.is_empty()
            && expected_nonce.as_bytes().ct_eq(supplied.as_bytes()).into();
        if !matches {
            self.record_login_failure("oidc", None, &audit, "handshake_nonce_mismatch")
                .await;
            return Err(CoreError::Unauthorized(
                "Invalid OIDC handshake nonce".into(),
            ));
        }
        let (user_id, subject) = self
            .authenticate_oidc_callback(state, code, true, &audit)
            .await?;
        self.auth
            .issue_device_session_for_user(
                user_id,
                "oidc",
                Some(subject),
                meta,
                audit.ip_address,
                audit.user_agent,
            )
            .await
    }

    pub async fn oidc_callback_with_prev(
        &self,
        state: &str,
        code: &str,
        audit: AuditContext,
        previous_session_token: Option<&str>,
    ) -> Result<(AuthPrincipal, String), CoreError> {
        let cfg = self.settings.get_auth_public().await?;
        let (user_id, subject) = self
            .authenticate_oidc_callback(state, code, false, &audit)
            .await?;
        self.auth
            .issue_session_for_user_with_options(
                user_id,
                "oidc",
                Some(subject),
                audit.ip_address,
                audit.user_agent,
                Some(cfg.session_lifetime_days),
                previous_session_token,
            )
            .await
    }

    async fn authenticate_oidc_callback(
        &self,
        state: &str,
        code: &str,
        expected_device: bool,
        audit: &AuditContext,
    ) -> Result<(marquee_domain::UserId, String), CoreError> {
        let Some(peek) = self.oidc_states.get(state).await else {
            self.record_login_failure("oidc", None, audit, "invalid_or_expired_state")
                .await;
            return Err(CoreError::Unauthorized(
                "Invalid or expired OIDC state".into(),
            ));
        };
        if peek.handshake_nonce.is_some() != expected_device {
            self.record_login_failure("oidc", None, audit, "oidc_flow_mismatch")
                .await;
            return Err(CoreError::Unauthorized(
                "Invalid or expired OIDC state".into(),
            ));
        }
        let Some(pending) = self.oidc_states.remove(state).await else {
            self.record_login_failure("oidc", None, audit, "invalid_or_expired_state")
                .await;
            return Err(CoreError::Unauthorized(
                "Invalid or expired OIDC state".into(),
            ));
        };

        let cfg = self.settings.get_auth_public().await?;
        if !cfg.oidc.enabled {
            return Err(CoreError::Forbidden(
                "OIDC authentication is disabled".into(),
            ));
        }

        // Reject stale in-flight OIDC flows if the configured issuer, client_id, or TLS mode changed (FED-06).
        let configured_issuer_norm = normalize_provider_issuer(&cfg.oidc.issuer_url);
        let pending_issuer_norm = normalize_provider_issuer(&pending.expected_issuer);
        if configured_issuer_norm != pending_issuer_norm
            || cfg.oidc.client_id.trim() != pending.client_id
            || cfg.oidc.allow_insecure_tls != pending.allow_insecure_tls
        {
            self.record_login_failure("oidc", None, audit, "oidc_config_changed")
                .await;
            return Err(CoreError::Unauthorized(
                "OIDC configuration changed during login; please try again".into(),
            ));
        }

        let secrets = self.settings.get_auth_secrets().await?;

        let token = match self
            .oidc_http
            .exchange_code(OidcTokenExchangeRequest {
                token_endpoint: &pending.token_endpoint,
                code,
                redirect_uri: pending.redirect_uri.as_str(),
                client_id: pending.client_id.as_str(),
                client_secret: secrets.oidc_client_secret.as_deref(),
                code_verifier: pending.code_verifier.expose_secret(),
                auth_method: pending.token_auth_method,
                allow_insecure_tls: pending.allow_insecure_tls,
                require_public: pending.issuer_resolved_public,
            })
            .await
        {
            Ok(tok) => tok,
            Err(OidcHttpError::Unauthorized(msg)) => {
                self.record_login_failure("oidc", None, audit, "token_endpoint_rejected")
                    .await;
                return Err(CoreError::Unauthorized(msg));
            }
            Err(err) => return Err(CoreError::External(err.to_string())),
        };

        // Per OpenID Connect Core 1.0 §3.1.3.3, an id_token is required in the Authorization Code
        // flow and must be cryptographically verified (JWKS signature, iss, aud, azp, exp, iat, nbf, nonce).
        let Some(id_tok) = non_empty_trimmed(token.id_token.as_deref()) else {
            self.record_login_failure("oidc", None, audit, "missing_id_token")
                .await;
            return Err(CoreError::Unauthorized(
                "OIDC provider did not return an id_token".into(),
            ));
        };

        let id_claims = match self
            .verify_oidc_id_token(
                &pending.jwks_uri,
                pending.allow_insecure_tls,
                pending.issuer_resolved_public,
                id_tok,
                &pending.expected_issuer,
                &pending.client_id,
                &pending.nonce,
            )
            .await
        {
            Ok(claims) => claims,
            Err(err) => {
                self.record_login_failure("oidc", None, audit, "id_token_verification_failed")
                    .await;
                return Err(err);
            }
        };

        // Fail closed on userinfo failures whenever group-to-role sync is enabled and the
        // configured group claim is absent from the verified id_token (H-5).
        let group_claim_key = cfg.oidc.group_claim.trim();
        let needs_userinfo_groups = !cfg.oidc.group_role_map.is_empty()
            && !group_claim_key.is_empty()
            && !id_claims
                .extra
                .get(group_claim_key)
                .is_some_and(|v| !v.is_null());

        let claims: OidcClaims = if let Some(ref userinfo_url) = pending.userinfo_endpoint {
            if let Some(access_token) = non_empty_trimmed(token.access_token.as_deref()) {
                match self
                    .oidc_http
                    .fetch_userinfo_json(
                        userinfo_url,
                        access_token,
                        pending.allow_insecure_tls,
                        pending.issuer_resolved_public,
                    )
                    .await
                {
                    Ok(ui_json) => {
                        let mut ui_claims: OidcClaims = serde_json::from_value(ui_json)
                            .map_err(|e| {
                                CoreError::External(format!("Invalid OIDC userinfo JSON: {e}"))
                            })?;
                        if ui_claims.sub.trim() != id_claims.sub.trim() {
                            self.record_login_failure(
                                "oidc",
                                None,
                                audit,
                                "userinfo_subject_mismatch",
                            )
                            .await;
                            return Err(CoreError::Unauthorized(
                                "OIDC userinfo subject does not match verified id_token subject"
                                    .into(),
                            ));
                        }
                        if non_empty_trimmed(ui_claims.preferred_username.as_deref()).is_none() {
                            ui_claims.preferred_username = id_claims.preferred_username;
                        }
                        if non_empty_trimmed(ui_claims.name.as_deref()).is_none() {
                            ui_claims.name = id_claims.name;
                        }
                        if non_empty_trimmed(ui_claims.email.as_deref()).is_none() {
                            ui_claims.email = id_claims.email;
                            ui_claims.email_verified = id_claims.email_verified;
                        } else if ui_claims.email_verified.is_none()
                            && ui_claims.email == id_claims.email
                        {
                            ui_claims.email_verified = id_claims.email_verified;
                        }
                        for (k, v) in id_claims.extra {
                            match ui_claims.extra.get(&k) {
                                Some(existing) if !is_empty_claim_value(existing) => {}
                                _ => {
                                    ui_claims.extra.insert(k, v);
                                }
                            }
                        }
                        ui_claims
                    }
                    Err(OidcHttpError::SsrfBlocked(msg)) => {
                        self.record_login_failure("oidc", None, audit, "userinfo_ssrf_blocked")
                            .await;
                        return Err(CoreError::External(msg));
                    }
                    Err(OidcHttpError::Unauthorized(msg)) => {
                        self.record_login_failure("oidc", None, audit, "userinfo_rejected")
                            .await;
                        return Err(CoreError::Unauthorized(msg));
                    }
                    Err(err) if needs_userinfo_groups => {
                        self.record_login_failure(
                            "oidc",
                            None,
                            audit,
                            "userinfo_required_for_groups_failed",
                        )
                        .await;
                        return Err(CoreError::External(format!(
                            "OIDC userinfo endpoint is required for group-role mapping but failed: {err}"
                        )));
                    }
                    Err(err) => {
                        // id_token was already cryptographically verified via JWKS and carries
                        // any required group claim; fall back on transient/5xx userinfo outages.
                        tracing::warn!(
                            error = %err,
                            "OIDC userinfo endpoint failed transiently; falling back to verified id_token claims"
                        );
                        id_claims
                    }
                }
            } else if needs_userinfo_groups {
                self.record_login_failure(
                    "oidc",
                    None,
                    audit,
                    "userinfo_missing_access_token_for_groups",
                )
                .await;
                return Err(CoreError::External(
                    "OIDC token response omitted access_token required to fetch group claims from userinfo"
                        .into(),
                ));
            } else {
                tracing::warn!(
                    "OIDC token response omitted access_token for userinfo endpoint; falling back to verified id_token claims"
                );
                id_claims
            }
        } else {
            id_claims
        };

        let subject = claims.sub.trim();
        let raw_email = non_empty_trimmed(claims.email.as_deref());
        // Only persist OIDC email onto `users.email` when verified by the IdP (FED-06).
        let verified_email = if claims.email_verified == Some(true) {
            raw_email
        } else {
            None
        };
        let username = non_empty_trimmed(claims.preferred_username.as_deref())
            .or_else(|| non_empty_trimmed(claims.name.as_deref()))
            .or_else(|| raw_email.and_then(|e| non_empty_trimmed(e.split('@').next())))
            .map(str::to_string)
            .unwrap_or_else(|| format!("oidc_{}", subject.chars().take(12).collect::<String>()));

        let oidc_groups = extract_claim_groups(&claims.extra, &cfg.oidc.group_claim);
        let resolved_roles =
            resolve_mapped_roles(&oidc_groups, &cfg.oidc.group_role_map, &cfg.oidc.default_role);

        let user_id = self
            .resolve_or_provision_identity(IdentityResolutionInput {
                provider: "oidc",
                provider_issuer: &pending_issuer_norm,
                subject,
                username_hint: &username,
                email: verified_email,
                auto_provision: cfg.oidc.auto_provision,
                roles: resolved_roles,
                audit,
            })
            .await?;

        Ok((user_id, subject.to_string()))
    }

    pub async fn test_oidc_discovery(
        &self,
        issuer_url: &str,
        allow_insecure_tls: bool,
    ) -> Result<OidcDiscoveryTestResult, CoreError> {
        let discovery = self
            .fetch_oidc_discovery(issuer_url, allow_insecure_tls, "issuer_url", true)
            .await?;

        Ok(OidcDiscoveryTestResult {
            issuer: discovery.expected_issuer,
            authorization_endpoint: discovery.authorization_endpoint.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_expected_issuer_requires_non_empty_match() {
        assert!(resolve_expected_issuer("https://idp.example.com/", None).is_err());
        assert!(resolve_expected_issuer("https://idp.example.com/", Some("")).is_err());
        assert!(resolve_expected_issuer("https://idp.example.com", Some("   ")).is_err());
        assert_eq!(
            resolve_expected_issuer("https://idp.example.com", Some("https://idp.example.com/"))
                .unwrap(),
            "https://idp.example.com/"
        );
        assert!(
            resolve_expected_issuer("https://idp.example.com", Some("https://evil.example.com"))
                .is_err()
        );
    }

    #[test]
    fn normalize_oidc_scopes_always_includes_openid() {
        assert_eq!(
            normalize_oidc_scopes("profile email"),
            "openid profile email"
        );
        assert_eq!(
            normalize_oidc_scopes("openid profile groups"),
            "openid profile groups"
        );
        assert_eq!(normalize_oidc_scopes("   "), "openid");
    }

    #[test]
    fn validate_redirect_uri_rejects_bad_schemes_creds_and_controls() {
        assert!(validate_redirect_uri("https://app.example.com/cb").is_ok());
        assert!(validate_redirect_uri("http://localhost:3000/cb").is_ok());
        assert!(validate_redirect_uri("").is_err());
        assert!(validate_redirect_uri("javascript:alert(1)").is_err());
        assert!(validate_redirect_uri("https://user:pass@app.example.com/cb").is_err());
        assert!(validate_redirect_uri("https://app.example.com/cb\r\nX: 1").is_err());
    }

    #[test]
    fn discovery_validation_enforces_https_blocks_metadata_and_embedded_creds() {
        let google = OidcDiscoveryDoc {
            issuer: Some("https://accounts.google.com".to_string()),
            authorization_endpoint: "https://accounts.google.com/o/oauth2/v2/auth".to_string(),
            token_endpoint: "https://oauth2.googleapis.com/token".to_string(),
            userinfo_endpoint: Some(
                "https://openidconnect.googleapis.com/v1/userinfo".to_string(),
            ),
            jwks_uri: Some("https://www.googleapis.com/oauth2/v3/certs".to_string()),
            token_endpoint_auth_methods_supported: None,
            issuer_resolved_public: true,
        };
        assert!(validate_oidc_discovery_doc("https://accounts.google.com", &google).is_ok());

        let embedded_cred = OidcDiscoveryDoc {
            issuer: Some("https://idp.example.com".to_string()),
            authorization_endpoint: "https://idp.example.com/auth".to_string(),
            token_endpoint: "https://user:pass@idp.example.com/token".to_string(),
            userinfo_endpoint: None,
            jwks_uri: Some("https://idp.example.com/jwks".to_string()),
            token_endpoint_auth_methods_supported: None,
            issuer_resolved_public: true,
        };
        assert!(validate_oidc_discovery_doc("https://idp.example.com", &embedded_cred).is_err());

        let meta_auth = OidcDiscoveryDoc {
            issuer: Some("http://idp.local:8080".to_string()),
            authorization_endpoint: "http://169.254.169.254/latest/meta-data/".to_string(),
            token_endpoint: "http://idp.local:8080/token".to_string(),
            userinfo_endpoint: None,
            jwks_uri: Some("http://idp.local:8080/jwks".to_string()),
            token_endpoint_auth_methods_supported: None,
            issuer_resolved_public: false,
        };
        assert!(validate_oidc_discovery_doc("http://idp.local:8080", &meta_auth).is_err());

        let downgrade_cases = [
            OidcDiscoveryDoc {
                issuer: Some("https://idp.example.com".to_string()),
                authorization_endpoint: "http://idp.example.com/auth".to_string(),
                token_endpoint: "https://idp.example.com/token".to_string(),
                userinfo_endpoint: None,
                jwks_uri: Some("https://idp.example.com/jwks".to_string()),
                token_endpoint_auth_methods_supported: None,
                issuer_resolved_public: true,
            },
            OidcDiscoveryDoc {
                issuer: Some("https://idp.example.com".to_string()),
                authorization_endpoint: "https://idp.example.com/auth".to_string(),
                token_endpoint: "http://idp.example.com/token".to_string(),
                userinfo_endpoint: None,
                jwks_uri: Some("https://idp.example.com/jwks".to_string()),
                token_endpoint_auth_methods_supported: None,
                issuer_resolved_public: true,
            },
            OidcDiscoveryDoc {
                issuer: Some("https://idp.example.com".to_string()),
                authorization_endpoint: "https://idp.example.com/auth".to_string(),
                token_endpoint: "https://idp.example.com/token".to_string(),
                userinfo_endpoint: Some("http://idp.example.com/userinfo".to_string()),
                jwks_uri: Some("https://idp.example.com/jwks".to_string()),
                token_endpoint_auth_methods_supported: None,
                issuer_resolved_public: true,
            },
            OidcDiscoveryDoc {
                issuer: Some("https://idp.example.com".to_string()),
                authorization_endpoint: "https://idp.example.com/auth".to_string(),
                token_endpoint: "https://idp.example.com/token".to_string(),
                userinfo_endpoint: None,
                jwks_uri: Some("http://idp.example.com/jwks".to_string()),
                token_endpoint_auth_methods_supported: None,
                issuer_resolved_public: true,
            },
        ];
        for doc in downgrade_cases {
            assert!(validate_oidc_discovery_doc("https://idp.example.com", &doc).is_err());
        }

        let local_dev = OidcDiscoveryDoc {
            issuer: Some("http://localhost:8080".to_string()),
            authorization_endpoint: "http://localhost:8080/auth".to_string(),
            token_endpoint: "http://localhost:8080/token".to_string(),
            userinfo_endpoint: Some("http://localhost:8080/userinfo".to_string()),
            jwks_uri: Some("http://localhost:8080/jwks".to_string()),
            token_endpoint_auth_methods_supported: None,
            issuer_resolved_public: false,
        };
        assert!(validate_oidc_discovery_doc("http://localhost:8080", &local_dev).is_ok());
    }

    #[tokio::test]
    async fn backchannel_ssrf_blocks_public_to_private_pivot_but_allows_split_horizon_lan() {
        let public_pivot = ValidatedOidcDiscovery {
            expected_issuer: "https://evil-idp.example.com".to_string(),
            authorization_endpoint: Url::parse("https://evil-idp.example.com/auth").unwrap(),
            token_endpoint: "https://127.0.0.1:9898/token".to_string(),
            token_auth_method: OidcTokenAuthMethod::ClientSecretPost,
            userinfo_endpoint: None,
            jwks_uri: "https://192.168.1.50/jwks".to_string(),
            issuer_resolved_public: true,
        };
        assert!(validate_oidc_discovery_backchannels(&public_pivot).await.is_err());

        let split_horizon = ValidatedOidcDiscovery {
            expected_issuer: "https://auth.myhomelab.com".to_string(),
            authorization_endpoint: Url::parse("https://auth.myhomelab.com/auth").unwrap(),
            token_endpoint: "https://auth.myhomelab.com/api/oidc/token".to_string(),
            token_auth_method: OidcTokenAuthMethod::ClientSecretPost,
            userinfo_endpoint: Some("https://auth.myhomelab.com/api/oidc/userinfo".to_string()),
            jwks_uri: "https://auth.myhomelab.com/jwks.json".to_string(),
            issuer_resolved_public: false,
        };
        assert!(validate_oidc_discovery_backchannels(&split_horizon).await.is_ok());
    }
}
